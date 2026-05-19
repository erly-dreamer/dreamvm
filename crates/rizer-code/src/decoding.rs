//! Decoding of `code:all_loaded/0`, `code:which/1`, `code:module_status/1`,
//! `code:purge/1`, and `code:soft_purge/1` RPC replies.
//!
//! Five public entry points:
//! - [`parse_all_loaded_reply`]: decodes the `all_loaded/0` module list.
//! - [`parse_which_reply`]: decodes the `which/1` source location.
//!   Returns `Ok(None)` when OTP returned `non_existing`.
//! - [`parse_module_status_reply`]: decodes the `module_status/1` atom.
//! - [`parse_purge_reply`]: decodes the `purge/1` boolean as a typed
//!   `PurgeResult`.
//! - [`parse_soft_purge_reply`]: decodes the `soft_purge/1` boolean as a
//!   typed `SoftPurgeResult`. **`false` -> `BlockedByProcess`, not an
//!   error.** The distinction is load-bearing for callers.
//!
//! **No fallback fabrication.** Any unexpected shape returns a typed error
//! carrying a `TermDescription` of the bad term; nothing is synthesised.

use rizer_etf::Term;

use crate::error::{CodeError, describe_term};
use crate::types::{ModuleEntry, ModuleSource, ModuleStatus, PurgeResult, SoftPurgeResult};

// ---------------------------------------------------------------------------
// code:all_loaded/0
// ---------------------------------------------------------------------------

/// Parse the reply from `code:all_loaded()`.
///
/// Reply is a list of `{Module, Loaded}` two-tuples. Returns `Ok(vec![])`
/// for an empty list.
///
/// Each tuple is decoded to a `ModuleEntry { module, source }`. The `source`
/// is one of `File(path)`, `Preloaded`, or `CoverCompiled`.
///
/// Returns `Err(CodeError::UnexpectedReply)` when the term is not a list.
/// Returns `Err(CodeError::WrongElementType)` when a list element is not a
/// two-element tuple.
/// Returns `Err(CodeError::WrongValueType)` when the module or loaded fields
/// have unexpected types.
///
/// Reference: `lib/kernel/src/code.erl:794-797`.
pub fn parse_all_loaded_reply(term: Term) -> Result<Vec<ModuleEntry>, CodeError> {
    let call = "code:all_loaded";
    let elements = match term {
        Term::Nil => return Ok(vec![]),
        Term::List { elements, .. } => elements,
        other => {
            return Err(CodeError::UnexpectedReply {
                call,
                got: describe_term(&other),
            });
        }
    };
    let mut entries = Vec::with_capacity(elements.len());
    for elem in elements {
        let (module_term, loaded_term) = match elem {
            Term::Tuple(ref fields) if fields.len() == 2 => match elem {
                Term::Tuple(mut fields) => {
                    let loaded = fields.remove(1);
                    let module = fields.remove(0);
                    (module, loaded)
                }
                _ => unreachable!(),
            },
            other => {
                return Err(CodeError::WrongElementType {
                    call,
                    got: describe_term(&other),
                });
            }
        };
        let module = match module_term {
            Term::Atom(a) => a,
            other => {
                return Err(CodeError::WrongValueType {
                    key: "module",
                    call,
                    got: describe_term(&other),
                });
            }
        };
        let source = decode_loaded_filename(loaded_term, call)?;
        entries.push(ModuleEntry { module, source });
    }
    Ok(entries)
}

// ---------------------------------------------------------------------------
// code:which/1
// ---------------------------------------------------------------------------

/// Parse the reply from `code:which(Module)`.
///
/// Returns:
/// - `Ok(None)` when OTP returned `non_existing` (the module is not loaded
///   and cannot be found on the code path).
/// - `Ok(Some(ModuleSource::File(path)))` for a file path.
/// - `Ok(Some(ModuleSource::Preloaded))` for the atom `preloaded`.
/// - `Ok(Some(ModuleSource::CoverCompiled))` for the atom `cover_compiled`.
/// - `Err(...)` on any other shape.
///
/// Reference: `lib/kernel/src/code.erl:1779-1789`.
pub fn parse_which_reply(term: Term) -> Result<Option<ModuleSource>, CodeError> {
    let call = "code:which";
    match &term {
        Term::Atom(a) if a.as_str() == "non_existing" => return Ok(None),
        Term::Atom(_) | Term::List { .. } | Term::Nil => {}
        other => {
            return Err(CodeError::UnexpectedReply {
                call,
                got: describe_term(other),
            });
        }
    }
    let source = decode_loaded_filename(term, call)?;
    Ok(Some(source))
}

// ---------------------------------------------------------------------------
// code:module_status/1
// ---------------------------------------------------------------------------

/// Parse the reply from `code:module_status(Module)`.
///
/// Maps OTP atoms to `ModuleStatus` variants:
/// - `not_loaded` -> `ModuleStatus::NotLoaded`
/// - `loaded`     -> `ModuleStatus::Loaded`
/// - `modified`   -> `ModuleStatus::Modified`
/// - `removed`    -> `ModuleStatus::Removed`
///
/// Returns `Err(CodeError::UnknownAtomValue)` for any other atom, and
/// `Err(CodeError::UnexpectedReply)` for non-atom terms.
///
/// Reference: `lib/kernel/src/code.erl:2049, 2083-2089`.
pub fn parse_module_status_reply(term: Term) -> Result<ModuleStatus, CodeError> {
    let call = "code:module_status";
    match &term {
        Term::Atom(a) => match a.as_str() {
            "not_loaded" => Ok(ModuleStatus::NotLoaded),
            "loaded" => Ok(ModuleStatus::Loaded),
            "modified" => Ok(ModuleStatus::Modified),
            "removed" => Ok(ModuleStatus::Removed),
            other => Err(CodeError::UnknownAtomValue {
                what: "module_status",
                value: other.to_owned(),
                call,
            }),
        },
        other => Err(CodeError::UnexpectedReply {
            call,
            got: describe_term(other),
        }),
    }
}

// ---------------------------------------------------------------------------
// code:purge/1
// ---------------------------------------------------------------------------

/// Parse the reply from `code:purge(Module)`.
///
/// OTP returns `true` if old code existed and was purged, `false` otherwise.
/// Both are success: the decoder returns `PurgeResult { had_old_code: bool }`.
/// The caller can inspect `had_old_code` to know whether any cleanup actually
/// occurred.
///
/// Reference: `lib/kernel/src/code.erl:720-722`.
pub fn parse_purge_reply(term: Term) -> Result<PurgeResult, CodeError> {
    let call = "code:purge";
    match &term {
        Term::Atom(a) if a.as_str() == "true" => Ok(PurgeResult { had_old_code: true }),
        Term::Atom(a) if a.as_str() == "false" => Ok(PurgeResult {
            had_old_code: false,
        }),
        other => Err(CodeError::UnexpectedReply {
            call,
            got: describe_term(other),
        }),
    }
}

// ---------------------------------------------------------------------------
// code:soft_purge/1
// ---------------------------------------------------------------------------

/// Parse the reply from `code:soft_purge(Module)`.
///
/// OTP returns `true` when the purge succeeded, `false` when at least one
/// process is still using the old version. The decoder maps these to typed
/// variants:
///
/// - `true`  -> `SoftPurgeResult::Purged`
/// - `false` -> `SoftPurgeResult::BlockedByProcess`
///
/// **`BlockedByProcess` is NOT an error.** It is a semantically distinct
/// success state meaning "the module has living processes using the old
/// version; the purge did not proceed." Callers must handle this explicitly.
/// Coercing it to `Ok(false)` or surfacing it as an error would hide
/// information the caller needs to make correct decisions.
///
/// Reference: `lib/kernel/src/code.erl:738-740`;
/// `lib/kernel/doc/references/code.md`.
pub fn parse_soft_purge_reply(term: Term) -> Result<SoftPurgeResult, CodeError> {
    let call = "code:soft_purge";
    match &term {
        Term::Atom(a) if a.as_str() == "true" => Ok(SoftPurgeResult::Purged),
        Term::Atom(a) if a.as_str() == "false" => Ok(SoftPurgeResult::BlockedByProcess),
        other => Err(CodeError::UnexpectedReply {
            call,
            got: describe_term(other),
        }),
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Decode a `loaded_filename()` term: path string, `preloaded`, or
/// `cover_compiled`. Returns a typed `CodeError` on any other shape.
fn decode_loaded_filename(term: Term, call: &'static str) -> Result<ModuleSource, CodeError> {
    match term {
        Term::Atom(a) if a.as_str() == "preloaded" => Ok(ModuleSource::Preloaded),
        Term::Atom(a) if a.as_str() == "cover_compiled" => Ok(ModuleSource::CoverCompiled),
        Term::Atom(other) => Err(CodeError::WrongValueType {
            key: "loaded",
            call,
            got: describe_term(&Term::Atom(other)),
        }),
        // Paths arrive as either a binary string or a charlist.
        // OTP returns file:filename() which on most platforms is a charlist
        // (a list of codepoints) or, with unicode:characters_to_binary, a
        // binary. In practice, via RPC over dist, paths come as charlists.
        Term::List { .. } | Term::Nil => {
            let path = decode_charlist_path(term, call)?;
            Ok(ModuleSource::File(path))
        }
        // Binary strings (rare over dist but handle defensively).
        Term::Binary(bytes) => {
            let path = String::from_utf8(bytes).map_err(|_| CodeError::WrongValueType {
                key: "loaded",
                call,
                got: rizer_etf::TermDescription::OtherShape,
            })?;
            Ok(ModuleSource::File(path))
        }
        other => Err(CodeError::WrongValueType {
            key: "loaded",
            call,
            got: describe_term(&other),
        }),
    }
}

/// Decode an OTP charlist (list of codepoint integers) to a Rust `String`.
fn decode_charlist_path(term: Term, call: &'static str) -> Result<String, CodeError> {
    let elements = match term {
        Term::Nil => return Ok(String::new()),
        Term::List { elements, .. } => elements,
        other => {
            return Err(CodeError::WrongValueType {
                key: "loaded",
                call,
                got: describe_term(&other),
            });
        }
    };
    let mut s = String::with_capacity(elements.len());
    for elem in &elements {
        let code: u32 = match elem {
            Term::SmallInteger(n) => u32::from(*n),
            Term::Integer(n) if *n >= 0 => *n as u32,
            other => {
                return Err(CodeError::WrongValueType {
                    key: "loaded",
                    call,
                    got: describe_term(other),
                });
            }
        };
        let ch = char::from_u32(code).ok_or(CodeError::WrongValueType {
            key: "loaded",
            call,
            got: rizer_etf::TermDescription::OtherShape,
        })?;
        s.push(ch);
    }
    Ok(s)
}

// ---------------------------------------------------------------------------
// Unit tests -- internal (not the public tests/ integration tests)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use rizer_etf::TermDescription;
    use rizer_symbols::Atom;

    fn atom(s: &str) -> Atom {
        Atom::from_utf8(s.as_bytes()).unwrap()
    }

    fn atom_term(s: &str) -> Term {
        Term::Atom(atom(s))
    }

    fn small_int(n: u8) -> Term {
        Term::SmallInteger(n)
    }

    fn charlist(s: &str) -> Term {
        let elems: Vec<Term> = s.chars().map(|c| Term::SmallInteger(c as u8)).collect();
        if elems.is_empty() {
            Term::Nil
        } else {
            Term::List {
                elements: elems,
                tail: Box::new(Term::Nil),
            }
        }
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

    fn tuple2(a: Term, b: Term) -> Term {
        Term::Tuple(vec![a, b])
    }

    // ---- all_loaded ----

    #[test]
    fn all_loaded_empty_list_returns_empty_vec() {
        let result = parse_all_loaded_reply(Term::Nil);
        assert_eq!(result.unwrap(), vec![]);
    }

    #[test]
    fn all_loaded_file_entry_decodes() {
        let entry = tuple2(atom_term("kernel"), charlist("/usr/lib/erlang/kernel.beam"));
        let term = proper_list(vec![entry]);
        let result = parse_all_loaded_reply(term).unwrap();
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].module.as_str(), "kernel");
        assert_eq!(
            result[0].source,
            ModuleSource::File("/usr/lib/erlang/kernel.beam".to_owned())
        );
    }

    #[test]
    fn all_loaded_preloaded_entry_decodes() {
        let entry = tuple2(atom_term("erlang"), atom_term("preloaded"));
        let term = proper_list(vec![entry]);
        let result = parse_all_loaded_reply(term).unwrap();
        assert_eq!(result[0].source, ModuleSource::Preloaded);
    }

    #[test]
    fn all_loaded_cover_compiled_entry_decodes() {
        let entry = tuple2(atom_term("mymod"), atom_term("cover_compiled"));
        let term = proper_list(vec![entry]);
        let result = parse_all_loaded_reply(term).unwrap();
        assert_eq!(result[0].source, ModuleSource::CoverCompiled);
    }

    #[test]
    fn all_loaded_non_list_is_unexpected_reply() {
        let result = parse_all_loaded_reply(atom_term("badrpc"));
        assert!(
            matches!(result, Err(CodeError::UnexpectedReply { .. })),
            "{result:?}"
        );
    }

    #[test]
    fn all_loaded_non_tuple_element_is_wrong_element_type() {
        let term = proper_list(vec![atom_term("not_a_tuple")]);
        let result = parse_all_loaded_reply(term);
        assert!(
            matches!(result, Err(CodeError::WrongElementType { .. })),
            "{result:?}"
        );
    }

    #[test]
    fn all_loaded_non_atom_module_is_wrong_value_type() {
        let entry = tuple2(small_int(42), atom_term("preloaded"));
        let term = proper_list(vec![entry]);
        let result = parse_all_loaded_reply(term);
        assert!(
            matches!(result, Err(CodeError::WrongValueType { key: "module", .. })),
            "{result:?}"
        );
    }

    // ---- which ----

    #[test]
    fn which_non_existing_returns_none() {
        let result = parse_which_reply(atom_term("non_existing"));
        assert_eq!(result.unwrap(), None);
    }

    #[test]
    fn which_preloaded_returns_some_preloaded() {
        let result = parse_which_reply(atom_term("preloaded"));
        assert_eq!(result.unwrap(), Some(ModuleSource::Preloaded));
    }

    #[test]
    fn which_cover_compiled_returns_some_cover_compiled() {
        let result = parse_which_reply(atom_term("cover_compiled"));
        assert_eq!(result.unwrap(), Some(ModuleSource::CoverCompiled));
    }

    #[test]
    fn which_file_path_charlist_returns_some_file() {
        let path = "/usr/lib/erlang/kernel.beam";
        let result = parse_which_reply(charlist(path)).unwrap();
        assert_eq!(result, Some(ModuleSource::File(path.to_owned())));
    }

    #[test]
    fn which_unknown_atom_is_wrong_value_type() {
        let result = parse_which_reply(atom_term("some_unknown_atom"));
        assert!(
            matches!(result, Err(CodeError::WrongValueType { key: "loaded", .. })),
            "{result:?}"
        );
    }

    #[test]
    fn which_integer_is_unexpected_reply() {
        let result = parse_which_reply(Term::SmallInteger(42));
        assert!(
            matches!(result, Err(CodeError::UnexpectedReply { .. })),
            "{result:?}"
        );
    }

    // ---- module_status ----

    #[test]
    fn module_status_not_loaded() {
        assert_eq!(
            parse_module_status_reply(atom_term("not_loaded")).unwrap(),
            ModuleStatus::NotLoaded
        );
    }

    #[test]
    fn module_status_loaded() {
        assert_eq!(
            parse_module_status_reply(atom_term("loaded")).unwrap(),
            ModuleStatus::Loaded
        );
    }

    #[test]
    fn module_status_modified() {
        assert_eq!(
            parse_module_status_reply(atom_term("modified")).unwrap(),
            ModuleStatus::Modified
        );
    }

    #[test]
    fn module_status_removed() {
        assert_eq!(
            parse_module_status_reply(atom_term("removed")).unwrap(),
            ModuleStatus::Removed
        );
    }

    #[test]
    fn module_status_unknown_atom_is_unknown_atom_value() {
        let result = parse_module_status_reply(atom_term("weird_status"));
        assert!(
            matches!(
                result,
                Err(CodeError::UnknownAtomValue {
                    what: "module_status",
                    ..
                })
            ),
            "{result:?}"
        );
    }

    #[test]
    fn module_status_non_atom_is_unexpected_reply() {
        let result = parse_module_status_reply(Term::SmallInteger(0));
        assert!(
            matches!(result, Err(CodeError::UnexpectedReply { .. })),
            "{result:?}"
        );
    }

    // ---- purge ----

    #[test]
    fn purge_true_returns_had_old_code_true() {
        let result = parse_purge_reply(atom_term("true")).unwrap();
        assert_eq!(result, PurgeResult { had_old_code: true });
    }

    #[test]
    fn purge_false_returns_had_old_code_false() {
        let result = parse_purge_reply(atom_term("false")).unwrap();
        assert_eq!(
            result,
            PurgeResult {
                had_old_code: false
            }
        );
    }

    #[test]
    fn purge_unexpected_term_is_error() {
        let result = parse_purge_reply(Term::SmallInteger(1));
        assert!(
            matches!(
                result,
                Err(CodeError::UnexpectedReply {
                    call: "code:purge",
                    ..
                })
            ),
            "{result:?}"
        );
    }

    // ---- soft_purge ----

    #[test]
    fn soft_purge_true_returns_purged() {
        let result = parse_soft_purge_reply(atom_term("true")).unwrap();
        assert_eq!(result, SoftPurgeResult::Purged);
    }

    /// CRITICAL: `false` from `soft_purge` must map to `BlockedByProcess`,
    /// NOT to an error and NOT to `Ok(false)`. This is the load-bearing
    /// semantic distinction.
    #[test]
    fn soft_purge_false_returns_blocked_by_process_not_an_error() {
        let result = parse_soft_purge_reply(atom_term("false")).unwrap();
        assert_eq!(result, SoftPurgeResult::BlockedByProcess);
    }

    #[test]
    fn soft_purge_unexpected_term_is_error() {
        let result = parse_soft_purge_reply(Term::SmallInteger(0));
        assert!(
            matches!(
                result,
                Err(CodeError::UnexpectedReply {
                    call: "code:soft_purge",
                    ..
                })
            ),
            "{result:?}"
        );
    }

    // ---- TermDescription display in errors ----

    #[test]
    fn unexpected_reply_carries_term_description() {
        let result = parse_all_loaded_reply(atom_term("badrpc"));
        let Err(CodeError::UnexpectedReply { got, .. }) = result else {
            panic!("expected UnexpectedReply");
        };
        assert!(matches!(got, TermDescription::Atom(_)));
    }
}
