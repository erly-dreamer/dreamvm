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
//! `CprofError::InvalidCount`. Improper lists return `InvalidShape`;
//! cprof itself never produces them.

use erly_etf::{BigInt, Sign, Term};
use erly_symbols::{Atom, Mfa};

use crate::cprof::error::CprofError;
use crate::cprof::types::{CprofAnalysis, CprofFunction, CprofModule};

/// Parse a pre-decoded [`erly_etf::Term`] into a [`CprofAnalysis`].
///
/// Accepts two shapes:
/// - 2-tuple `{AllCallCount, ModList}` from `analyse/0` or
///   `analyse(Limit)`.
/// - 3-tuple `{Mod, ModCallCount, FuncList}` from `analyse(Mod)` or
///   `analyse(Mod, Limit)`, lifted to a single-module `CprofAnalysis`.
pub(crate) fn parse_term(mut term: Term) -> Result<CprofAnalysis, CprofError> {
    match &mut term {
        Term::Tuple(elements) => match elements.len() {
            2 => parse_analyse_01(std::mem::take(elements)),
            3 => parse_analyse_2(std::mem::take(elements)),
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

    // OTP computes AllCallCount by summing the published module counts
    // (cprof.erl:332-336), so a contradicting total is not stock output.
    let module_sum = modules
        .iter()
        .map(|m| m.mod_call_count)
        .fold(0u64, u64::saturating_add);
    if module_sum != total_call_count {
        return Err(CprofError::InvalidShape {
            detail: format!(
                "total_call_count {total_call_count} does not match the sum of module counts {module_sum}"
            ),
        });
    }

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

    let cprof_module = build_module(module, mod_call_count, functions)?;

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

fn parse_module_entry(mut term: Term) -> Result<CprofModule, CprofError> {
    let elements = match &mut term {
        Term::Tuple(v) if v.len() == 3 => std::mem::take(v),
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

    let cprof_module = build_module(module, mod_call_count, functions)?;
    Ok(cprof_module)
}

/// Assemble a [`CprofModule`] once the raw fields are decoded, checking the
/// two invariants OTP's producer guarantees (cprof.erl:373-383):
///
/// - every function MFA is built from the enclosing module atom, so a
///   function row attributed to a different module is not stock output;
/// - `mod_call_count` sums every function in the module before the
///   `Limit` filter, so it is never below the retained sum.
///
/// Both checks run once here at the decode boundary; the model and
/// [`CprofModule::hidden_call_count`] trust them afterwards.
fn build_module(
    module: Atom,
    mod_call_count: u64,
    functions: Vec<CprofFunction>,
) -> Result<CprofModule, CprofError> {
    for f in &functions {
        if f.mfa.module != module {
            return Err(CprofError::InvalidShape {
                detail: format!(
                    "function {}/{} is attributed to module {} but appeared under module entry {}",
                    f.mfa.module.as_str(),
                    f.mfa.function.as_str(),
                    f.mfa.module.as_str(),
                    module.as_str()
                ),
            });
        }
    }

    let visible = functions
        .iter()
        .map(|f| f.call_count)
        .fold(0u64, u64::saturating_add);
    if visible > mod_call_count {
        return Err(CprofError::InvalidShape {
            detail: format!(
                "mod_call_count {mod_call_count} is below the sum of retained function counts {visible}"
            ),
        });
    }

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

fn parse_func_entry(mut term: Term) -> Result<CprofFunction, CprofError> {
    let elements = match &mut term {
        Term::Tuple(v) if v.len() == 2 => std::mem::take(v),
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

fn parse_mfa(mut term: Term) -> Result<Mfa, CprofError> {
    let elements = match &mut term {
        Term::Tuple(v) if v.len() == 3 => std::mem::take(v),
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
    let arity = match &arity_term {
        Term::SmallInteger(n) => *n as u32,
        Term::Integer(n) if *n >= 0 => *n as u32,
        Term::Integer(n) => {
            return Err(CprofError::InvalidMfa {
                detail: format!("MFA.arity is negative: {n}"),
            });
        }
        Term::BigInt(b) if b.sign == Sign::Negative => {
            return Err(CprofError::InvalidMfa {
                detail: format!("MFA.arity is a negative BigInt ({} digits)", b.digits.len()),
            });
        }
        Term::BigInt(b) => {
            // BigInt arity would be astronomically large; reject anything
            // that doesn't fit in u32.
            let n = bigint_to_u64(b, "MFA.arity").map_err(|e| match e {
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

    Ok(Mfa {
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
    match &term {
        Term::SmallInteger(n) => Ok(*n as u64),
        Term::Integer(n) if *n >= 0 => Ok(*n as u64),
        Term::Integer(n) => Err(CprofError::InvalidCount {
            field,
            detail: format!("negative integer: {n}"),
        }),
        Term::BigInt(b) if b.sign == Sign::Negative => Err(CprofError::InvalidCount {
            field,
            detail: format!("negative BigInt ({} digits)", b.digits.len()),
        }),
        Term::BigInt(b) => bigint_to_u64(b, field),
        other => Err(CprofError::InvalidCount {
            field,
            detail: format!("not an integer: {other:?}"),
        }),
    }
}

/// Convert a [`BigInt`] to `u64`, or return `InvalidCount` if it is
/// negative or overflows.
///
/// The conversion itself is [`erly_etf::bigint_to_u64`]; this wrapper only
/// attaches the cprof diagnostic -- `field` names the slot in the term
/// being decoded (e.g. `"total_call_count"`), and the detail reports the
/// digit count, which is what tells a reader how far past `u64::MAX` the
/// value was. Both arms report a digit count rather than the `BigInt`
/// itself: `LARGE_BIG_EXT` admits up to `2^32 - 1` digit bytes, so
/// rendering the value into an error string reached from a network reply
/// is unbounded output on a decode path.
fn bigint_to_u64(b: &BigInt, field: &'static str) -> Result<u64, CprofError> {
    erly_etf::bigint_to_u64(b).ok_or_else(|| CprofError::InvalidCount {
        field,
        detail: if b.sign == Sign::Negative {
            format!("negative BigInt ({} digits)", b.digits.len())
        } else {
            format!("BigInt too large to fit in u64 ({} digits)", b.digits.len())
        },
    })
}

/// Extract an atom from a term. Returns `InvalidShape` on non-atom input.
/// `field` names the slot for the error message at sites that propagate
/// `InvalidShape` directly (the MFA call sites map this to `InvalidMfa` and
/// supply their own detail).
fn extract_atom(term: Term, field: &str) -> Result<Atom, CprofError> {
    match &term {
        Term::Atom(a) => Ok(a.clone()),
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
fn extract_proper_list(mut term: Term, context: &str) -> Result<Vec<Term>, CprofError> {
    match &mut term {
        Term::Nil => Ok(Vec::new()),
        Term::List { elements, tail } => {
            if **tail != Term::Nil {
                return Err(CprofError::InvalidShape {
                    detail: format!(
                        "{context}: improper list tail (expected Nil, got {tail:?}); \
                         cprof never returns improper lists -- the -dialyzer pragma \
                         in cprof.erl is a false-positive silencer"
                    ),
                });
            }
            Ok(std::mem::take(elements))
        }
        other => Err(CprofError::InvalidShape {
            detail: format!("{context}: expected a list, got {other:?}"),
        }),
    }
}
