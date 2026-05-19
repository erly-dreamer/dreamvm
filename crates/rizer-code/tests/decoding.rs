//! Integration tests for the `code` BIF reply decoders.
//!
//! Happy paths and typed-error paths for all five parse functions.
//! Per ADR 0017's test-allocation discipline these tests are pure-function
//! sans-io; they build `Term` values by hand and assert the decoded output.
//! The real-OTP round-trip lives in `rizer-code-live/tests/realotp.rs`.

use rizer_code::{
    CodeError, ModuleEntry, ModuleSource, ModuleStatus, PurgeResult, SoftPurgeResult,
    parse_all_loaded_reply, parse_module_status_reply, parse_purge_reply, parse_soft_purge_reply,
    parse_which_reply,
};
use rizer_etf::Term;
use rizer_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).unwrap()
}

fn atom_term(s: &str) -> Term {
    Term::Atom(atom(s))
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

// ---------------------------------------------------------------------------
// code:all_loaded/0
// ---------------------------------------------------------------------------

/// Empty list reply decodes to an empty vec.
#[test]
fn all_loaded_empty_list_returns_empty_vec() {
    let result = parse_all_loaded_reply(Term::Nil).unwrap();
    assert_eq!(result, vec![]);
}

/// Single entry with a file path decodes to `File(path)`.
#[test]
fn all_loaded_single_file_entry_decodes() {
    let path = "/usr/lib/erlang/lib/kernel-9.0/ebin/kernel.beam";
    let entry = tuple2(atom_term("kernel"), charlist(path));
    let term = proper_list(vec![entry]);
    let result = parse_all_loaded_reply(term).unwrap();
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].module.as_str(), "kernel");
    assert_eq!(
        result[0].source,
        ModuleSource::File(path.to_owned()),
        "file path should decode verbatim"
    );
}

/// `preloaded` atom decodes to `Preloaded`.
#[test]
fn all_loaded_preloaded_atom_decodes() {
    let entry = tuple2(atom_term("erlang"), atom_term("preloaded"));
    let term = proper_list(vec![entry]);
    let result = parse_all_loaded_reply(term).unwrap();
    assert_eq!(result[0].source, ModuleSource::Preloaded);
}

/// `cover_compiled` atom decodes to `CoverCompiled`.
#[test]
fn all_loaded_cover_compiled_atom_decodes() {
    let entry = tuple2(atom_term("mymod"), atom_term("cover_compiled"));
    let term = proper_list(vec![entry]);
    let result = parse_all_loaded_reply(term).unwrap();
    assert_eq!(result[0].source, ModuleSource::CoverCompiled);
}

/// Multiple entries decode in order.
#[test]
fn all_loaded_multiple_entries_decoded_in_order() {
    let path_k = "/erlang/kernel.beam";
    let path_s = "/erlang/stdlib.beam";
    let entries = vec![
        tuple2(atom_term("kernel"), charlist(path_k)),
        tuple2(atom_term("stdlib"), charlist(path_s)),
        tuple2(atom_term("erlang"), atom_term("preloaded")),
    ];
    let term = proper_list(entries);
    let result = parse_all_loaded_reply(term).unwrap();
    assert_eq!(result.len(), 3);
    assert_eq!(result[0].module.as_str(), "kernel");
    assert_eq!(result[1].module.as_str(), "stdlib");
    assert_eq!(result[2].source, ModuleSource::Preloaded);
}

/// Non-list reply is `UnexpectedReply`.
#[test]
fn all_loaded_non_list_is_unexpected_reply() {
    let result = parse_all_loaded_reply(atom_term("badrpc"));
    assert!(
        matches!(
            result,
            Err(CodeError::UnexpectedReply {
                call: "code:all_loaded",
                ..
            })
        ),
        "{result:?}"
    );
}

/// Non-tuple list element is `WrongElementType`.
#[test]
fn all_loaded_non_tuple_element_is_wrong_element_type() {
    let term = proper_list(vec![atom_term("not_a_tuple")]);
    let result = parse_all_loaded_reply(term);
    assert!(
        matches!(
            result,
            Err(CodeError::WrongElementType {
                call: "code:all_loaded",
                ..
            })
        ),
        "{result:?}"
    );
}

/// Integer where a module atom is expected is `WrongValueType`.
#[test]
fn all_loaded_integer_module_is_wrong_value_type() {
    let entry = tuple2(Term::SmallInteger(99), atom_term("preloaded"));
    let term = proper_list(vec![entry]);
    let result = parse_all_loaded_reply(term);
    assert!(
        matches!(
            result,
            Err(CodeError::WrongValueType {
                key: "module",
                call: "code:all_loaded",
                ..
            })
        ),
        "{result:?}"
    );
}

/// Unknown atom in the `loaded` field is `WrongValueType`.
#[test]
fn all_loaded_unknown_atom_loaded_is_wrong_value_type() {
    let entry = tuple2(atom_term("mymod"), atom_term("some_atom_that_isnt_a_path"));
    let term = proper_list(vec![entry]);
    let result = parse_all_loaded_reply(term);
    assert!(
        matches!(result, Err(CodeError::WrongValueType { key: "loaded", .. })),
        "{result:?}"
    );
}

// ---------------------------------------------------------------------------
// code:which/1
// ---------------------------------------------------------------------------

/// `non_existing` -> `None`.
#[test]
fn which_non_existing_returns_none() {
    assert_eq!(parse_which_reply(atom_term("non_existing")).unwrap(), None);
}

/// `preloaded` -> `Some(Preloaded)`.
#[test]
fn which_preloaded_returns_some_preloaded() {
    assert_eq!(
        parse_which_reply(atom_term("preloaded")).unwrap(),
        Some(ModuleSource::Preloaded)
    );
}

/// `cover_compiled` -> `Some(CoverCompiled)`.
#[test]
fn which_cover_compiled_returns_some_cover_compiled() {
    assert_eq!(
        parse_which_reply(atom_term("cover_compiled")).unwrap(),
        Some(ModuleSource::CoverCompiled)
    );
}

/// File charlist -> `Some(File(path))`.
#[test]
fn which_charlist_path_returns_some_file() {
    let path = "/usr/lib/erlang/lib/kernel-9.0/ebin/kernel.beam";
    let result = parse_which_reply(charlist(path)).unwrap();
    assert_eq!(result, Some(ModuleSource::File(path.to_owned())));
}

/// Empty charlist -> `Some(File(""))`.
#[test]
fn which_empty_charlist_returns_some_empty_file() {
    // OTP uses empty string for auto-generated modules.
    let result = parse_which_reply(Term::Nil).unwrap();
    assert_eq!(result, Some(ModuleSource::File("".to_owned())));
}

/// Unknown atom is `WrongValueType`.
#[test]
fn which_unknown_atom_is_wrong_value_type() {
    let result = parse_which_reply(atom_term("some_alien_atom"));
    assert!(
        matches!(result, Err(CodeError::WrongValueType { key: "loaded", .. })),
        "{result:?}"
    );
}

/// Non-atom / non-list term is `UnexpectedReply`.
#[test]
fn which_integer_is_unexpected_reply() {
    let result = parse_which_reply(Term::SmallInteger(42));
    assert!(
        matches!(
            result,
            Err(CodeError::UnexpectedReply {
                call: "code:which",
                ..
            })
        ),
        "{result:?}"
    );
}

/// Tuple is `UnexpectedReply`.
#[test]
fn which_tuple_is_unexpected_reply() {
    let t = Term::Tuple(vec![atom_term("ok"), atom_term("bad")]);
    let result = parse_which_reply(t);
    assert!(
        matches!(result, Err(CodeError::UnexpectedReply { .. })),
        "{result:?}"
    );
}

// ---------------------------------------------------------------------------
// code:module_status/1
// ---------------------------------------------------------------------------

#[test]
fn module_status_not_loaded_decodes() {
    assert_eq!(
        parse_module_status_reply(atom_term("not_loaded")).unwrap(),
        ModuleStatus::NotLoaded
    );
}

#[test]
fn module_status_loaded_decodes() {
    assert_eq!(
        parse_module_status_reply(atom_term("loaded")).unwrap(),
        ModuleStatus::Loaded
    );
}

#[test]
fn module_status_modified_decodes() {
    assert_eq!(
        parse_module_status_reply(atom_term("modified")).unwrap(),
        ModuleStatus::Modified
    );
}

#[test]
fn module_status_removed_decodes() {
    assert_eq!(
        parse_module_status_reply(atom_term("removed")).unwrap(),
        ModuleStatus::Removed
    );
}

/// Unknown atom -> `UnknownAtomValue`.
#[test]
fn module_status_unknown_atom_is_error() {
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

/// Non-atom -> `UnexpectedReply`.
#[test]
fn module_status_non_atom_is_unexpected_reply() {
    let result = parse_module_status_reply(Term::SmallInteger(0));
    assert!(
        matches!(
            result,
            Err(CodeError::UnexpectedReply {
                call: "code:module_status",
                ..
            })
        ),
        "{result:?}"
    );
}

// ---------------------------------------------------------------------------
// code:purge/1
// ---------------------------------------------------------------------------

/// `true` -> `PurgeResult { had_old_code: true }`.
#[test]
fn purge_true_returns_had_old_code_true() {
    assert_eq!(
        parse_purge_reply(atom_term("true")).unwrap(),
        PurgeResult { had_old_code: true }
    );
}

/// `false` -> `PurgeResult { had_old_code: false }`. Both are success.
#[test]
fn purge_false_returns_had_old_code_false() {
    assert_eq!(
        parse_purge_reply(atom_term("false")).unwrap(),
        PurgeResult {
            had_old_code: false
        }
    );
}

/// Integer -> `UnexpectedReply`.
#[test]
fn purge_integer_is_unexpected_reply() {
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

// ---------------------------------------------------------------------------
// code:soft_purge/1
// ---------------------------------------------------------------------------

/// `true` -> `SoftPurgeResult::Purged`.
#[test]
fn soft_purge_true_returns_purged() {
    assert_eq!(
        parse_soft_purge_reply(atom_term("true")).unwrap(),
        SoftPurgeResult::Purged
    );
}

/// `false` -> `SoftPurgeResult::BlockedByProcess`.
///
/// CRITICAL: this must NOT be an error. `false` from `soft_purge` means
/// "the purge was declined because a process is still using the old version."
/// This is a semantically valid outcome that callers must be able to handle.
#[test]
fn soft_purge_false_is_blocked_by_process_not_error() {
    let result = parse_soft_purge_reply(atom_term("false")).unwrap();
    assert_eq!(
        result,
        SoftPurgeResult::BlockedByProcess,
        "`false` from soft_purge must decode to BlockedByProcess, not an error"
    );
}

/// Integer -> `UnexpectedReply`.
#[test]
fn soft_purge_integer_is_unexpected_reply() {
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

/// Unknown atom -> `UnexpectedReply` (not `UnknownAtomValue`; the only valid
/// atoms for boolean BIF returns are `true` and `false`).
#[test]
fn soft_purge_unknown_atom_is_unexpected_reply() {
    let result = parse_soft_purge_reply(atom_term("maybe"));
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

// ---------------------------------------------------------------------------
// Structural: ModuleEntry is Debug + Clone + PartialEq
// ---------------------------------------------------------------------------

#[test]
fn module_entry_derives_clone_and_eq() {
    let entry = ModuleEntry {
        module: atom("kernel"),
        source: ModuleSource::Preloaded,
    };
    let cloned = entry.clone();
    assert_eq!(entry, cloned);
}
