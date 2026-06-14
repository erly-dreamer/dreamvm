//! Term-to-struct conversion for cprof analyse output.
//!
//! Entry point: [`parse_term`]. The function accepts either the aggregate
//! 2-tuple shape returned by `cprof:analyse/0` and
//! `cprof:analyse(Limit)`, or the single-module 3-tuple shape returned
//! by `cprof:analyse(Mod)` and `cprof:analyse(Mod, Limit)`. The
//! distinction is made by inspecting the top-level tuple arity.
//!
//! Integer extraction handles `SmallInteger(u8)`, `Integer(i32)`
//! (non-negative only), and `BigInt` (positive/zero, fits in u64).
//! Negative integers and overflowing BigInts return
//! `CprofError::InvalidCount`.
//!
//! The `-dialyzer({no_improper_lists, analyse/2})` pragma in
//! `cprof.erl` (above the `analyse/2` clause) is a false-positive
//! silencer: the actual return values are proper lists. The parser
//! rejects improper lists with `InvalidShape`.

use erly_etf::{BigInt, Sign, Term};
use erly_symbols::Atom;

use crate::error::CprofError;
use crate::types::{CprofAnalysis, CprofFunction, CprofMfa, CprofModule};

/// Parse a pre-decoded [`erly_etf::Term`] into a [`CprofAnalysis`].
///
/// Accepts two shapes:
/// - 2-tuple `{AllCallCount, ModList}` from `analyse/0` or
///   `analyse(Limit)`.
/// - 3-tuple `{Mod, ModCallCount, FuncList}` from `analyse(Mod)` or
///   `analyse(Mod, Limit)`, lifted to a single-module `CprofAnalysis`.
pub(crate) fn parse_term(term: Term) -> Result<CprofAnalysis, CprofError> {
    match term {
        Term::Tuple(elements) => match elements.len() {
            2 => parse_analyse_01(elements),
            3 => parse_analyse_2(elements),
            n => Err(CprofError::InvalidShape {
                detail: format!(
                    "expected aggregate 2-tuple or single-module 3-tuple, got {n}-tuple"
                ),
            }),
        },
        other => Err(CprofError::InvalidShape {
            detail: format!("expected a tuple at the top level, got {other:?}"),
        }),
    }
}

// ---------------------------------------------------------------------------
// Aggregate form: {AllCallCount, [ModEntry, ...]}
// ---------------------------------------------------------------------------

fn parse_analyse_01(mut elements: Vec<Term>) -> Result<CprofAnalysis, CprofError> {
    // elements has exactly 2 items; drain in order.
    let list_term = elements.pop().expect("len==2 checked");
    let count_term = elements.pop().expect("len==2 checked");

    let total_call_count = extract_count(count_term, "total_call_count")?;
    let modules = parse_module_list(list_term)?;

    Ok(CprofAnalysis {
        total_call_count,
        modules,
    })
}

// ---------------------------------------------------------------------------
// Single-module form: {Mod, ModCallCount, FuncList}
// ---------------------------------------------------------------------------

fn parse_analyse_2(mut elements: Vec<Term>) -> Result<CprofAnalysis, CprofError> {
    // elements has exactly 3 items.
    let func_list_term = elements.pop().expect("len==3 checked");
    let count_term = elements.pop().expect("len==3 checked");
    let mod_term = elements.pop().expect("len==3 checked");

    let module = extract_atom(mod_term, "module")?;
    let mod_call_count = extract_count(count_term, "mod_call_count")?;
    let functions = parse_func_list(func_list_term)?;

    let cprof_module = CprofModule {
        module,
        mod_call_count,
        functions,
    };

    Ok(CprofAnalysis {
        total_call_count: mod_call_count,
        modules: vec![cprof_module],
    })
}

// ---------------------------------------------------------------------------
// Module list: [{Mod, ModCallCount, FuncList}, ...]
// ---------------------------------------------------------------------------

fn parse_module_list(term: Term) -> Result<Vec<CprofModule>, CprofError> {
    let elements = extract_proper_list(term, "module list")?;
    elements.into_iter().map(parse_module_entry).collect()
}

fn parse_module_entry(term: Term) -> Result<CprofModule, CprofError> {
    let elements = match term {
        Term::Tuple(v) if v.len() == 3 => v,
        Term::Tuple(v) => {
            return Err(CprofError::InvalidShape {
                detail: format!(
                    "module entry: expected 3-tuple {{Mod, ModCallCount, FuncList}}, got {}-tuple",
                    v.len()
                ),
            });
        }
        other => {
            return Err(CprofError::InvalidShape {
                detail: format!(
                    "module entry: expected 3-tuple {{Mod, ModCallCount, FuncList}}, got {other:?}"
                ),
            });
        }
    };

    let mut iter = elements.into_iter();
    let mod_term = iter.next().expect("len==3");
    let count_term = iter.next().expect("len==3");
    let func_list_term = iter.next().expect("len==3");

    let module = extract_atom(mod_term, "module")?;
    let mod_call_count = extract_count(count_term, "mod_call_count")?;
    let functions = parse_func_list(func_list_term)?;

    Ok(CprofModule {
        module,
        mod_call_count,
        functions,
    })
}

// ---------------------------------------------------------------------------
// Function list: [{{Mod, Fun, Arity}, FuncCallCount}, ...]
// ---------------------------------------------------------------------------

fn parse_func_list(term: Term) -> Result<Vec<CprofFunction>, CprofError> {
    let elements = extract_proper_list(term, "function list")?;
    elements.into_iter().map(parse_func_entry).collect()
}

fn parse_func_entry(term: Term) -> Result<CprofFunction, CprofError> {
    let elements = match term {
        Term::Tuple(v) if v.len() == 2 => v,
        Term::Tuple(v) => {
            return Err(CprofError::InvalidShape {
                detail: format!(
                    "function entry: expected 2-tuple {{MFA, Count}}, got {}-tuple",
                    v.len()
                ),
            });
        }
        other => {
            return Err(CprofError::InvalidShape {
                detail: format!("function entry: expected 2-tuple {{MFA, Count}}, got {other:?}"),
            });
        }
    };

    let mut iter = elements.into_iter();
    let mfa_term = iter.next().expect("len==2");
    let count_term = iter.next().expect("len==2");

    let mfa = parse_mfa(mfa_term)?;
    let call_count = extract_count(count_term, "func_call_count")?;

    Ok(CprofFunction { mfa, call_count })
}

// ---------------------------------------------------------------------------
// MFA tuple: {Module, Function, Arity}
// ---------------------------------------------------------------------------

fn parse_mfa(term: Term) -> Result<CprofMfa, CprofError> {
    let elements = match term {
        Term::Tuple(v) if v.len() == 3 => v,
        Term::Tuple(v) => {
            return Err(CprofError::InvalidMfa {
                detail: format!(
                    "expected 3-tuple {{Module, Function, Arity}}, got {}-tuple",
                    v.len()
                ),
            });
        }
        other => {
            return Err(CprofError::InvalidMfa {
                detail: format!("expected 3-tuple {{Module, Function, Arity}}, got {other:?}"),
            });
        }
    };

    let mut iter = elements.into_iter();
    let mod_term = iter.next().expect("len==3");
    let fun_term = iter.next().expect("len==3");
    let arity_term = iter.next().expect("len==3");

    let module = extract_atom(mod_term, "MFA.module").map_err(|_| CprofError::InvalidMfa {
        detail: "MFA.module is not an atom".to_string(),
    })?;
    let function = extract_atom(fun_term, "MFA.function").map_err(|_| CprofError::InvalidMfa {
        detail: "MFA.function is not an atom".to_string(),
    })?;

    // Arity is a non-negative integer. We store it as u32 (permissive).
    let arity = match arity_term {
        Term::SmallInteger(n) => n as u32,
        Term::Integer(n) if n >= 0 => n as u32,
        Term::Integer(n) => {
            return Err(CprofError::InvalidMfa {
                detail: format!("MFA.arity is negative: {n}"),
            });
        }
        Term::BigInt(ref b) if b.sign == Sign::Negative => {
            return Err(CprofError::InvalidMfa {
                detail: format!("MFA.arity is a negative BigInt: {b:?}"),
            });
        }
        Term::BigInt(b) => {
            // BigInt arity would be astronomically large; reject anything
            // that doesn't fit in u32.
            let n = bigint_to_u64(&b, "MFA.arity").map_err(|e| match e {
                CprofError::InvalidCount { detail, .. } => CprofError::InvalidMfa { detail },
                other => other,
            })?;
            if n > u32::MAX as u64 {
                return Err(CprofError::InvalidMfa {
                    detail: format!("MFA.arity overflows u32: {n}"),
                });
            }
            n as u32
        }
        other => {
            return Err(CprofError::InvalidMfa {
                detail: format!("MFA.arity is not an integer: {other:?}"),
            });
        }
    };

    Ok(CprofMfa {
        module,
        function,
        arity,
    })
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Extract a non-negative integer count from a term.
///
/// Handles `SmallInteger(u8)`, `Integer(i32)` (non-negative only), and
/// `BigInt` (positive or zero, fits in u64). All other shapes and
/// negative values return `CprofError::InvalidCount`.
fn extract_count(term: Term, field: &'static str) -> Result<u64, CprofError> {
    match term {
        Term::SmallInteger(n) => Ok(n as u64),
        Term::Integer(n) if n >= 0 => Ok(n as u64),
        Term::Integer(n) => Err(CprofError::InvalidCount {
            field,
            detail: format!("negative integer: {n}"),
        }),
        Term::BigInt(ref b) if b.sign == Sign::Negative => Err(CprofError::InvalidCount {
            field,
            detail: format!("negative BigInt: {b:?}"),
        }),
        Term::BigInt(b) => bigint_to_u64(&b, field),
        other => Err(CprofError::InvalidCount {
            field,
            detail: format!("not an integer: {other:?}"),
        }),
    }
}

/// Convert a non-negative [`BigInt`] to `u64`, or return `InvalidCount`
/// if the value overflows.
///
/// `field` names the slot in the cprof term being decoded (e.g.
/// `"AllCallCount"`) and is included in the error message.
///
/// Also used by `erly-cprof-blocking` and `erly-cprof-tokio` to decode
/// the integer reply from `cprof:start/*`, `stop/0`, and `restart/0`.
pub fn bigint_to_u64(b: &BigInt, field: &'static str) -> Result<u64, CprofError> {
    // digits are little-endian base-256. Anything beyond 8 bytes overflows u64.
    if b.digits.len() > 8 {
        return Err(CprofError::InvalidCount {
            field,
            detail: format!("BigInt too large to fit in u64 ({} digits)", b.digits.len()),
        });
    }
    let mut result: u64 = 0;
    for (i, &byte) in b.digits.iter().enumerate() {
        result |= (byte as u64) << (8 * i);
    }
    Ok(result)
}

/// Extract an atom from a term. Returns `InvalidShape` on non-atom input.
/// `field` names the slot for the error message at sites that propagate
/// `InvalidShape` directly (the MFA call sites map this to `InvalidMfa` and
/// supply their own detail).
fn extract_atom(term: Term, field: &str) -> Result<Atom, CprofError> {
    match term {
        Term::Atom(a) => Ok(a),
        other => Err(CprofError::InvalidShape {
            detail: format!("expected atom for {field}, got {other:?}"),
        }),
    }
}

/// Extract a proper list from a term.
///
/// - `Term::Nil` -> empty `Vec`.
/// - `Term::List { elements, tail: Nil }` -> the elements.
/// - `Term::List { tail: non-Nil }` -> `InvalidShape` (improper list).
/// - Any other term -> `InvalidShape`.
fn extract_proper_list(term: Term, context: &str) -> Result<Vec<Term>, CprofError> {
    match term {
        Term::Nil => Ok(Vec::new()),
        Term::List { elements, tail } => {
            if *tail != Term::Nil {
                return Err(CprofError::InvalidShape {
                    detail: format!(
                        "{context}: improper list tail (expected Nil, got {tail:?}); \
                         cprof never returns improper lists -- the -dialyzer pragma \
                         in cprof.erl is a false-positive silencer"
                    ),
                });
            }
            Ok(elements)
        }
        other => Err(CprofError::InvalidShape {
            detail: format!("{context}: expected a list, got {other:?}"),
        }),
    }
}
