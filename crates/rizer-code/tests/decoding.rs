//! Integration tests for the `code` BIF reply decoders.
//!
//! Happy paths and typed-error paths for all eight parse functions.
//! Per ADR 0017's test-allocation discipline these tests are pure-function
//! sans-io; they build `Term` values by hand and assert the decoded output.
//! The real-OTP round-trip lives in `rizer-code-blocking/tests/realotp.rs`.

use rizer_code::{
    CodeError, CodeMode, ModuleEntry, ModuleSource, ModuleStatus, PurgeResult, SoftPurgeResult,
    parse_all_loaded_reply, parse_get_mode_reply, parse_get_path_reply,
    parse_module_status_all_reply, parse_module_status_list_reply, parse_module_status_reply,
    parse_purge_reply, parse_soft_purge_reply, parse_which_reply,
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

/// Build a charlist `Term` from a Rust string.
///
/// Accepts full Unicode: codepoints that fit in a `u8` are emitted as
/// `SmallInteger`; wider codepoints are emitted as `Integer` (i32 per
/// `rizer-etf`'s `Term` enum).
fn charlist(s: &str) -> Term {
    let elems: Vec<Term> = s
        .chars()
        .map(|c| {
            let n = c as u32;
            if n <= u8::MAX as u32 {
                Term::SmallInteger(n as u8)
            } else {
                Term::Integer(n as i32)
            }
        })
        .collect();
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
// code:module_status/1 (list form)
// ---------------------------------------------------------------------------

const LIST_CALL: &str = "code:module_status/1[list]";

/// Happy path: two modules with distinct statuses.
#[test]
fn module_status_list_happy_path_decodes_in_order() {
    let reply = proper_list(vec![
        tuple2(atom_term("mymod"), atom_term("loaded")),
        tuple2(atom_term("othermod"), atom_term("removed")),
    ]);
    let result = parse_module_status_list_reply(reply, LIST_CALL).unwrap();
    assert_eq!(result.len(), 2);
    assert_eq!(result[0].0.as_str(), "mymod");
    assert_eq!(result[0].1, ModuleStatus::Loaded);
    assert_eq!(result[1].0.as_str(), "othermod");
    assert_eq!(result[1].1, ModuleStatus::Removed);
}

/// All four status atoms decode correctly.
#[test]
fn module_status_list_all_four_status_atoms_decode() {
    let reply = proper_list(vec![
        tuple2(atom_term("a"), atom_term("not_loaded")),
        tuple2(atom_term("b"), atom_term("loaded")),
        tuple2(atom_term("c"), atom_term("modified")),
        tuple2(atom_term("d"), atom_term("removed")),
    ]);
    let result = parse_module_status_list_reply(reply, LIST_CALL).unwrap();
    assert_eq!(result[0].1, ModuleStatus::NotLoaded);
    assert_eq!(result[1].1, ModuleStatus::Loaded);
    assert_eq!(result[2].1, ModuleStatus::Modified);
    assert_eq!(result[3].1, ModuleStatus::Removed);
}

/// Empty list (caller passed an empty module slice) decodes to empty vec.
#[test]
fn module_status_list_empty_list_returns_empty_vec() {
    let result = parse_module_status_list_reply(Term::Nil, LIST_CALL).unwrap();
    assert_eq!(result, vec![]);
}

/// `{badrpc, {'EXIT', noproc}}` surfaces as `BadRpc` with the correct call
/// label.
#[test]
fn module_status_list_badrpc_exit_noproc_returns_bad_rpc() {
    let reason = Term::Tuple(vec![atom_term("EXIT"), atom_term("noproc")]);
    let badrpc = Term::Tuple(vec![atom_term("badrpc"), reason.clone()]);
    let result = parse_module_status_list_reply(badrpc, LIST_CALL);
    let Err(CodeError::BadRpc { call, reason: got }) = result else {
        panic!("expected BadRpc, got {result:?}");
    };
    assert_eq!(call, LIST_CALL);
    assert_eq!(*got, reason);
}

/// A tuple with the wrong arity inside the list surfaces as `WrongElementType`.
#[test]
fn module_status_list_wrong_tuple_arity_is_wrong_element_type() {
    // A 3-tuple instead of a 2-tuple.
    let bad_elem = Term::Tuple(vec![
        atom_term("mymod"),
        atom_term("loaded"),
        atom_term("extra"),
    ]);
    let reply = proper_list(vec![bad_elem]);
    let result = parse_module_status_list_reply(reply, LIST_CALL);
    assert!(
        matches!(result, Err(CodeError::WrongElementType { .. })),
        "expected WrongElementType for 3-tuple element, got {result:?}"
    );
}

/// A non-atom in the module position is `WrongValueType`.
#[test]
fn module_status_list_non_atom_module_is_wrong_value_type() {
    let reply = proper_list(vec![tuple2(Term::SmallInteger(99), atom_term("loaded"))]);
    let result = parse_module_status_list_reply(reply, LIST_CALL);
    assert!(
        matches!(result, Err(CodeError::WrongValueType { key: "module", .. })),
        "{result:?}"
    );
}

/// An unknown status atom surfaces as `UnknownAtomValue`.
#[test]
fn module_status_list_unknown_status_atom_is_unknown_atom_value() {
    let reply = proper_list(vec![tuple2(atom_term("mymod"), atom_term("future_status"))]);
    let result = parse_module_status_list_reply(reply, LIST_CALL);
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

/// Non-list reply is `UnexpectedReply`.
#[test]
fn module_status_list_non_list_is_unexpected_reply() {
    let result = parse_module_status_list_reply(atom_term("unexpected"), LIST_CALL);
    assert!(
        matches!(result, Err(CodeError::UnexpectedReply { .. })),
        "{result:?}"
    );
}

// ---------------------------------------------------------------------------
// code:purge/1
// ---------------------------------------------------------------------------

/// `true` -> `PurgeResult { did_kill: true }`.
#[test]
fn purge_true_returns_did_kill_true() {
    assert_eq!(
        parse_purge_reply(atom_term("true")).unwrap(),
        PurgeResult { did_kill: true }
    );
}

/// `false` -> `PurgeResult { did_kill: false }`. Both are success.
#[test]
fn purge_false_returns_did_kill_false() {
    assert_eq!(
        parse_purge_reply(atom_term("false")).unwrap(),
        PurgeResult { did_kill: false }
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
// code:module_status/0 (no-arg form)
// ---------------------------------------------------------------------------

/// Empty list reply decodes to an empty vec.
#[test]
fn module_status_all_empty_list_returns_empty_vec() {
    let result = parse_module_status_all_reply(Term::Nil).unwrap();
    assert_eq!(result, vec![]);
}

/// Mixed statuses decode in order.
#[test]
fn module_status_all_mixed_statuses_decode_in_order() {
    let entries = proper_list(vec![
        tuple2(atom_term("kernel"), atom_term("loaded")),
        tuple2(atom_term("mymod"), atom_term("modified")),
        tuple2(atom_term("oldmod"), atom_term("removed")),
        tuple2(atom_term("gone"), atom_term("not_loaded")),
    ]);
    let result = parse_module_status_all_reply(entries).unwrap();
    assert_eq!(result.len(), 4);
    assert_eq!(result[0].0.as_str(), "kernel");
    assert_eq!(result[0].1, ModuleStatus::Loaded);
    assert_eq!(result[1].1, ModuleStatus::Modified);
    assert_eq!(result[2].1, ModuleStatus::Removed);
    assert_eq!(result[3].1, ModuleStatus::NotLoaded);
}

/// Non-list reply is `UnexpectedReply`.
#[test]
fn module_status_all_non_list_is_unexpected_reply() {
    let result = parse_module_status_all_reply(atom_term("badrpc"));
    assert!(
        matches!(result, Err(CodeError::UnexpectedReply { .. })),
        "{result:?}"
    );
}

/// Non-tuple element is `WrongElementType`.
#[test]
fn module_status_all_non_tuple_element_is_wrong_element_type() {
    let result = parse_module_status_all_reply(proper_list(vec![atom_term("not_a_tuple")]));
    assert!(
        matches!(result, Err(CodeError::WrongElementType { .. })),
        "{result:?}"
    );
}

/// Unknown status atom is `UnknownAtomValue`.
#[test]
fn module_status_all_unknown_status_atom_is_error() {
    let result = parse_module_status_all_reply(proper_list(vec![tuple2(
        atom_term("kernel"),
        atom_term("future_status"),
    )]));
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

// ---------------------------------------------------------------------------
// code:get_path/0
// ---------------------------------------------------------------------------

/// Empty list decodes to empty vec.
#[test]
fn get_path_empty_list_returns_empty_vec() {
    let result = parse_get_path_reply(Term::Nil).unwrap();
    assert_eq!(result, Vec::<String>::new());
}

/// Single charlist entry decodes to a String.
#[test]
fn get_path_single_charlist_entry_decodes() {
    let path = "/usr/lib/erlang/lib/kernel-9.0/ebin";
    let result = parse_get_path_reply(proper_list(vec![charlist(path)])).unwrap();
    assert_eq!(result, vec![path.to_owned()]);
}

/// Multiple entries decode in order.
#[test]
fn get_path_multiple_entries_decode_in_order() {
    let p1 = "/usr/lib/erlang/lib/kernel/ebin";
    let p2 = "/usr/lib/erlang/lib/stdlib/ebin";
    let result = parse_get_path_reply(proper_list(vec![charlist(p1), charlist(p2)])).unwrap();
    assert_eq!(result, vec![p1.to_owned(), p2.to_owned()]);
}

/// Non-list reply is `UnexpectedReply`.
#[test]
fn get_path_non_list_is_unexpected_reply() {
    let result = parse_get_path_reply(atom_term("badrpc"));
    assert!(
        matches!(result, Err(CodeError::UnexpectedReply { .. })),
        "{result:?}"
    );
}

/// Non-charlist element (integer, not a list) is `WrongElementType`.
#[test]
fn get_path_non_charlist_element_is_wrong_element_type() {
    let result = parse_get_path_reply(proper_list(vec![Term::SmallInteger(42)]));
    assert!(
        matches!(result, Err(CodeError::WrongElementType { .. })),
        "{result:?}"
    );
}

// ---------------------------------------------------------------------------
// code:get_mode/0
// ---------------------------------------------------------------------------

/// `interactive` -> `CodeMode::Interactive`.
#[test]
fn get_mode_interactive_decodes() {
    assert_eq!(
        parse_get_mode_reply(atom_term("interactive")).unwrap(),
        CodeMode::Interactive
    );
}

/// `embedded` -> `CodeMode::Embedded`.
#[test]
fn get_mode_embedded_decodes() {
    assert_eq!(
        parse_get_mode_reply(atom_term("embedded")).unwrap(),
        CodeMode::Embedded
    );
}

/// Unknown atom -> `UnknownCodeMode`.
#[test]
fn get_mode_unknown_atom_is_unknown_code_mode() {
    let result = parse_get_mode_reply(atom_term("future_mode"));
    assert!(
        matches!(
            result,
            Err(CodeError::UnknownCodeMode {
                call: "code:get_mode",
                ..
            })
        ),
        "{result:?}"
    );
}

/// Non-atom -> `UnexpectedReply`.
#[test]
fn get_mode_non_atom_is_unexpected_reply() {
    let result = parse_get_mode_reply(Term::SmallInteger(0));
    assert!(
        matches!(result, Err(CodeError::UnexpectedReply { .. })),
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

/// `CodeMode` derives `Debug + Clone + PartialEq`.
#[test]
fn code_mode_derives_clone_and_eq() {
    let m = CodeMode::Interactive;
    assert_eq!(m.clone(), CodeMode::Interactive);
}

// ---------------------------------------------------------------------------
// Improper charlist rejection
// ---------------------------------------------------------------------------

/// An improper charlist (proper prefix + non-Nil tail atom) must return
/// `Err`, not `Ok` with a silently-decoded prefix.
///
/// `[104, 105 | bad]` encodes "hi" as a charlist head but the tail is the
/// atom `bad`, making it improper.  The decoder must reject this rather than
/// silently returning "hi".
#[test]
fn all_loaded_improper_charlist_path_is_error() {
    let improper_charlist = Term::List {
        elements: vec![Term::SmallInteger(104), Term::SmallInteger(105)],
        tail: Box::new(atom_term("bad")),
    };
    let entry = tuple2(atom_term("mymod"), improper_charlist);
    let result = parse_all_loaded_reply(proper_list(vec![entry]));
    assert!(
        matches!(result, Err(CodeError::WrongValueType { key: "loaded", .. })),
        "expected WrongValueType for improper charlist, got {result:?}"
    );
}
