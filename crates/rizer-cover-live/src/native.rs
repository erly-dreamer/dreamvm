//! Pure functions for the native coverage path.
//!
//! Builds RPC argument terms and parses reply terms for the four OTP 27+
//! `code:` BIFs:
//!
//! - `code:coverage_support/0`
//! - `code:set_coverage_mode/1`
//! - `code:get_coverage/2`
//! - `code:reset_coverage/1`
//!
//! No I/O, no side-effects. All functions are tested directly in
//! `tests/unit.rs`.

use rizer_etf::{Term, term_to_u64};
use rizer_symbols::Atom;

use crate::error::CoverLiveError;
use crate::types::{
    ClauseCoverage, CoverageMode, CoverageSnapshot, FunctionCoverage, LineCoverage, ModuleCoverage,
};

// ---------------------------------------------------------------------------
// Stdlib skip set
// ---------------------------------------------------------------------------

/// Modules skipped by `ModuleFilter::All`.
///
/// OTP standard applications that must not be instrumented: instrumenting
/// kernel / stdlib can produce counter feedback loops or break the
/// instrumentation machinery itself. Any module whose name starts with
/// `cover_` is also excluded because that is likely OTP's own coverage server.
pub const STDLIB_SKIP_SET: &[&str] = &[
    "kernel",
    "stdlib",
    "compiler",
    "syntax_tools",
    "sasl",
    "tools",
    "runtime_tools",
    "observer",
    "public_key",
    "ssl",
    "crypto",
    "asn1",
];

/// Returns `true` if `module` should be excluded by `ModuleFilter::All`.
pub fn is_stdlib_module(module: &Atom) -> bool {
    let s = module.as_str();
    // Skip modules in the application-level skip set.
    if STDLIB_SKIP_SET.contains(&s) {
        return true;
    }
    // Skip the cover machinery itself.
    if s.starts_with("cover_") {
        return true;
    }
    false
}

// ---------------------------------------------------------------------------
// Atom helpers
// ---------------------------------------------------------------------------

pub fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("statically-known atom fits OTP cap")
}

fn proper_list(elems: Vec<Term>) -> Term {
    if elems.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements: elems,
            tail: Box::new(Term::Nil),
        }
    }
}

// ---------------------------------------------------------------------------
// code:coverage_support/0
// ---------------------------------------------------------------------------

/// Build the RPC args for `code:coverage_support/0`.
///
/// `coverage_support/0` takes no arguments; the args term is `[]`.
pub fn args_coverage_support() -> Term {
    Term::Nil
}

/// Parse the reply from `code:coverage_support/0`.
///
/// Returns `true` when the peer replied `true`, `false` for `false`.
/// Any other reply shape is `CoverLiveError::UnexpectedReply`.
pub fn parse_coverage_support(reply: Term) -> Result<bool, CoverLiveError> {
    match &reply {
        Term::Atom(a) if a.as_str() == "true" => Ok(true),
        Term::Atom(a) if a.as_str() == "false" => Ok(false),
        _ => Err(CoverLiveError::UnexpectedReply {
            context: "code:coverage_support/0",
            term: rizer_etf::describe_term(&reply),
        }),
    }
}

// ---------------------------------------------------------------------------
// code:set_coverage_mode/1
// ---------------------------------------------------------------------------

/// Encode a [`CoverageMode`] as the atom OTP expects for
/// `code:set_coverage_mode/1`.
///
/// `Branch` is form-patch only and has no native atom; callers must not
/// encode it via this path.
pub fn mode_to_atom(mode: CoverageMode) -> Atom {
    match mode {
        CoverageMode::Function => atom("function"),
        CoverageMode::FunctionCounters => atom("function_counters"),
        CoverageMode::Line => atom("line"),
        CoverageMode::LineCounters => atom("line_counters"),
        CoverageMode::Branch => {
            // Branch is form-patch only; the path-selection layer filters this
            // before we reach native encoding. This branch is unreachable in
            // correct code but we do not panic -- the path resolver gates it.
            atom("function")
        }
    }
}

/// Build the RPC args for `code:set_coverage_mode(Mode)`.
pub fn args_set_coverage_mode(mode: CoverageMode) -> Term {
    proper_list(vec![Term::Atom(mode_to_atom(mode))])
}

/// Parse the reply from `code:set_coverage_mode/1`.
///
/// OTP returns `PreviousMode :: coverage_mode()` (an atom). We accept any
/// atom; we do not validate the previous mode since consumers do not need it.
pub fn parse_set_coverage_mode(reply: Term) -> Result<(), CoverLiveError> {
    match &reply {
        Term::Atom(_) => Ok(()),
        _ => Err(CoverLiveError::UnexpectedReply {
            context: "code:set_coverage_mode/1",
            term: rizer_etf::describe_term(&reply),
        }),
    }
}

// ---------------------------------------------------------------------------
// code:get_coverage/2
// ---------------------------------------------------------------------------

/// Build the RPC args for `code:get_coverage(Mode, Module)`.
pub fn args_get_coverage(mode: CoverageMode, module: &Atom) -> Term {
    proper_list(vec![
        Term::Atom(mode_to_atom(mode)),
        Term::Atom(module.clone()),
    ])
}

/// Parse the reply from `code:get_coverage/2`.
///
/// OTP returns `{ok, CoverageList}` where `CoverageList` is a list of
/// `{Key, Count}` tuples. Key shapes vary by mode:
///
/// - `function` / `function_counters`: `{F, A}` (atom, integer).
/// - `line` / `line_counters`: `Line` (integer) in clause context.
///
/// For chunk A we return a flat `CoverageSnapshot` built from the raw term;
/// the exact per-mode term shapes are documented in the OTP 27 `code` man page.
///
/// On `{error, Reason}` from OTP, we surface `CoverNotAvailable` (the typical
/// reason is `not_supported` when the module was not compiled with coverage
/// support).
pub fn parse_get_coverage(
    mode: CoverageMode,
    module: Atom,
    reply: Term,
    snapshot: &mut CoverageSnapshot,
) -> Result<(), CoverLiveError> {
    // Borrow first for the error path; destructure by ref in the match.
    let shape = rizer_etf::describe_term(&reply);
    match reply {
        Term::Tuple(ref elems) if elems.len() == 2 => match &elems[0] {
            Term::Atom(a) if a.as_str() == "ok" => {
                let coverage_list = &elems[1];
                let mod_cov = decode_coverage_list(mode, module, coverage_list)?;
                snapshot.modules.push(mod_cov);
                Ok(())
            }
            Term::Atom(a) if a.as_str() == "error" => {
                let reason = format!("{:?}", rizer_etf::describe_term(&elems[1]));
                Err(CoverLiveError::CoverNotAvailable { reason })
            }
            _ => Err(CoverLiveError::UnexpectedReply {
                context: "code:get_coverage/2",
                term: shape,
            }),
        },
        _ => Err(CoverLiveError::UnexpectedReply {
            context: "code:get_coverage/2",
            term: shape,
        }),
    }
}

/// Decode the `CoverageList` term returned by `code:get_coverage/2` into a
/// [`ModuleCoverage`].
///
/// The list is a proper Erlang list of `{Key, Count}` tuples where:
/// - For `Function` / `FunctionCounters`: Key = `{FName :: atom(), Arity :: integer()}`
/// - For `Line` / `LineCounters`: Key = `{FName :: atom(), Arity :: integer(), Line :: integer()}`
///   (OTP 27 format; the line is bundled with the function identity).
fn decode_coverage_list(
    mode: CoverageMode,
    module: Atom,
    list_term: &Term,
) -> Result<ModuleCoverage, CoverLiveError> {
    let items = collect_list(list_term).ok_or_else(|| CoverLiveError::UnexpectedReply {
        context: "code:get_coverage/2 list",
        term: rizer_etf::describe_term(list_term),
    })?;

    // Group by function. We collect all coverage items into a flat vec first,
    // then coalesce into per-function records.
    let mut func_map: Vec<(Atom, u32, Vec<ClauseCoverage>, Vec<LineCoverage>)> = Vec::new();

    for item in &items {
        let Term::Tuple(kv) = item else {
            return Err(CoverLiveError::UnexpectedReply {
                context: "code:get_coverage/2 item",
                term: rizer_etf::describe_term(item),
            });
        };
        if kv.len() != 2 {
            return Err(CoverLiveError::UnexpectedReply {
                context: "code:get_coverage/2 item tuple arity",
                term: rizer_etf::describe_term(item),
            });
        }
        let key = &kv[0];
        let count_term = &kv[1];
        let count = decode_count(count_term)?;

        match mode {
            CoverageMode::Function | CoverageMode::FunctionCounters => {
                // Key = {FName, Arity}
                let (fname, arity) = decode_fa_key(key)?;
                let hit = count > 0;
                let call_count = if mode == CoverageMode::FunctionCounters {
                    Some(count)
                } else {
                    None
                };
                let clause = ClauseCoverage {
                    clause_index: 0,
                    hit,
                    call_count,
                };
                ensure_function(&mut func_map, fname, arity);
                let entry = func_map.last_mut().unwrap();
                entry.2.push(clause);
            }
            CoverageMode::Line | CoverageMode::LineCounters => {
                // Key = {FName, Arity, Line}  (OTP 27 line-coverage shape)
                let (fname, arity, line) = decode_fal_key(key)?;
                let hit = count > 0;
                let call_count = if mode == CoverageMode::LineCounters {
                    Some(count)
                } else {
                    None
                };
                let line_cov = LineCoverage {
                    line,
                    hit,
                    call_count,
                };
                ensure_function(&mut func_map, fname, arity);
                let entry = func_map.last_mut().unwrap();
                entry.3.push(line_cov);
            }
            CoverageMode::Branch => {
                // Branch is form-patch only; unreachable on the native path
                // because path selection blocks it before we get here.
                return Err(CoverLiveError::UnexpectedReply {
                    context: "code:get_coverage/2 branch mode on native path",
                    term: rizer_etf::describe_term(key),
                });
            }
        }
    }

    let functions = func_map
        .into_iter()
        .map(
            |(function, arity, clauses, line_coverage)| FunctionCoverage {
                function,
                arity,
                clauses,
                line_coverage,
                branch_coverage: Vec::new(),
            },
        )
        .collect();

    Ok(ModuleCoverage { module, functions })
}

fn ensure_function(
    map: &mut Vec<(Atom, u32, Vec<ClauseCoverage>, Vec<LineCoverage>)>,
    fname: Atom,
    arity: u32,
) {
    if !map.iter().any(|(f, a, _, _)| f == &fname && *a == arity) {
        map.push((fname, arity, Vec::new(), Vec::new()));
    }
}

fn decode_fa_key(key: &Term) -> Result<(Atom, u32), CoverLiveError> {
    let Term::Tuple(elems) = key else {
        return Err(CoverLiveError::UnexpectedReply {
            context: "code:get_coverage/2 FA key",
            term: rizer_etf::describe_term(key),
        });
    };
    if elems.len() != 2 {
        return Err(CoverLiveError::UnexpectedReply {
            context: "code:get_coverage/2 FA key arity",
            term: rizer_etf::describe_term(key),
        });
    }
    let fname = decode_atom(&elems[0])?;
    let arity = decode_arity(&elems[1])?;
    Ok((fname, arity))
}

fn decode_fal_key(key: &Term) -> Result<(Atom, u32, u32), CoverLiveError> {
    let Term::Tuple(elems) = key else {
        return Err(CoverLiveError::UnexpectedReply {
            context: "code:get_coverage/2 FAL key",
            term: rizer_etf::describe_term(key),
        });
    };
    if elems.len() != 3 {
        return Err(CoverLiveError::UnexpectedReply {
            context: "code:get_coverage/2 FAL key arity",
            term: rizer_etf::describe_term(key),
        });
    }
    let fname = decode_atom(&elems[0])?;
    let arity = decode_arity(&elems[1])?;
    let line = decode_arity(&elems[2])?;
    Ok((fname, arity, line))
}

fn decode_atom(t: &Term) -> Result<Atom, CoverLiveError> {
    match t {
        Term::Atom(a) => Ok(a.clone()),
        _ => Err(CoverLiveError::UnexpectedReply {
            context: "code:get_coverage/2 atom key",
            term: rizer_etf::describe_term(t),
        }),
    }
}

fn decode_arity(t: &Term) -> Result<u32, CoverLiveError> {
    term_to_u64(t)
        .map(|v| v as u32)
        .ok_or_else(|| CoverLiveError::UnexpectedReply {
            context: "code:get_coverage/2 arity/line integer",
            term: rizer_etf::describe_term(t),
        })
}

fn decode_count(t: &Term) -> Result<u64, CoverLiveError> {
    term_to_u64(t).ok_or_else(|| CoverLiveError::UnexpectedReply {
        context: "code:get_coverage/2 count",
        term: rizer_etf::describe_term(t),
    })
}

/// Collect a proper or nil Erlang list term into a `Vec<Term>`.
/// Returns `None` for improper lists or non-list terms.
fn collect_list(t: &Term) -> Option<Vec<Term>> {
    match t {
        Term::Nil => Some(Vec::new()),
        Term::List { elements, tail } => {
            if matches!(tail.as_ref(), Term::Nil) {
                Some(elements.clone())
            } else {
                None
            }
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// code:reset_coverage/1
// ---------------------------------------------------------------------------

/// Build the RPC args for `code:reset_coverage(Module)`.
pub fn args_reset_coverage(module: &Atom) -> Term {
    proper_list(vec![Term::Atom(module.clone())])
}

/// Parse the reply from `code:reset_coverage/1`.
///
/// OTP returns `ok` on success, `{error, Reason}` on failure.
pub fn parse_reset_coverage(reply: Term) -> Result<(), CoverLiveError> {
    match &reply {
        Term::Atom(a) if a.as_str() == "ok" => Ok(()),
        Term::Tuple(elems) if elems.len() == 2 => {
            if matches!(&elems[0], Term::Atom(a) if a.as_str() == "error") {
                let reason = format!("{:?}", rizer_etf::describe_term(&elems[1]));
                Err(CoverLiveError::CoverNotAvailable { reason })
            } else {
                Err(CoverLiveError::UnexpectedReply {
                    context: "code:reset_coverage/1",
                    term: rizer_etf::describe_term(&reply),
                })
            }
        }
        _ => Err(CoverLiveError::UnexpectedReply {
            context: "code:reset_coverage/1",
            term: rizer_etf::describe_term(&reply),
        }),
    }
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::CoverPath;
    use rizer_etf::Term;

    fn known_atom(s: &str) -> Atom {
        Atom::from_utf8(s.as_bytes()).unwrap()
    }

    #[test]
    fn coverage_support_true() {
        let reply = Term::Atom(known_atom("true"));
        assert!(parse_coverage_support(reply).unwrap());
    }

    #[test]
    fn coverage_support_false() {
        let reply = Term::Atom(known_atom("false"));
        assert!(!parse_coverage_support(reply).unwrap());
    }

    #[test]
    fn coverage_support_unexpected() {
        let reply = Term::Atom(known_atom("maybe"));
        assert!(matches!(
            parse_coverage_support(reply),
            Err(CoverLiveError::UnexpectedReply { .. })
        ));
    }

    #[test]
    fn set_coverage_mode_ok() {
        let reply = Term::Atom(known_atom("function"));
        assert!(parse_set_coverage_mode(reply).is_ok());
    }

    #[test]
    fn set_coverage_mode_unexpected() {
        let reply = Term::SmallInteger(42);
        assert!(matches!(
            parse_set_coverage_mode(reply),
            Err(CoverLiveError::UnexpectedReply { .. })
        ));
    }

    #[test]
    fn reset_coverage_ok() {
        let reply = Term::Atom(known_atom("ok"));
        assert!(parse_reset_coverage(reply).is_ok());
    }

    #[test]
    fn reset_coverage_error() {
        let reply = Term::Tuple(vec![
            Term::Atom(known_atom("error")),
            Term::Atom(known_atom("not_supported")),
        ]);
        assert!(matches!(
            parse_reset_coverage(reply),
            Err(CoverLiveError::CoverNotAvailable { .. })
        ));
    }

    #[test]
    fn get_coverage_error_reply() {
        let reply = Term::Tuple(vec![
            Term::Atom(known_atom("error")),
            Term::Atom(known_atom("not_supported")),
        ]);
        let mut snap = CoverageSnapshot {
            modules: Vec::new(),
            mode: CoverageMode::Function,
            path_used: CoverPath::Native,
            at: std::time::Instant::now(),
        };
        assert!(matches!(
            parse_get_coverage(
                CoverageMode::Function,
                known_atom("mymod"),
                reply,
                &mut snap
            ),
            Err(CoverLiveError::CoverNotAvailable { .. })
        ));
    }

    #[test]
    fn get_coverage_function_mode() {
        // Simulate {ok, [{{my_fun, 0}, 3}]}
        let key = Term::Tuple(vec![Term::Atom(known_atom("my_fun")), Term::Integer(0)]);
        let item = Term::Tuple(vec![key, Term::Integer(3)]);
        let list = Term::List {
            elements: vec![item],
            tail: Box::new(Term::Nil),
        };
        let reply = Term::Tuple(vec![Term::Atom(known_atom("ok")), list]);
        let mut snap = CoverageSnapshot {
            modules: Vec::new(),
            mode: CoverageMode::Function,
            path_used: CoverPath::Native,
            at: std::time::Instant::now(),
        };
        parse_get_coverage(
            CoverageMode::Function,
            known_atom("mymod"),
            reply,
            &mut snap,
        )
        .unwrap();
        assert_eq!(snap.modules.len(), 1);
        assert_eq!(snap.modules[0].functions.len(), 1);
        let f = &snap.modules[0].functions[0];
        assert_eq!(f.function.as_str(), "my_fun");
        assert_eq!(f.arity, 0);
        assert_eq!(f.clauses.len(), 1);
        assert!(f.clauses[0].hit, "count=3 => hit");
        assert_eq!(f.clauses[0].call_count, None);
    }

    #[test]
    fn is_stdlib_module_kernel() {
        assert!(is_stdlib_module(&known_atom("kernel")));
    }

    #[test]
    fn is_stdlib_module_cover_prefixed() {
        assert!(is_stdlib_module(&known_atom("cover_server")));
    }

    #[test]
    fn is_stdlib_module_user_module() {
        assert!(!is_stdlib_module(&known_atom("my_worker")));
    }
}
