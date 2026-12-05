use erly_etf::{Term, TermDescription};
use erly_inspect::code::{
    AddPathOutcome, CodeError, CodeMode, DelPathOutcome, DeleteResult, EnsureModulesLoadedOutcome,
    LoadErrorReason, LoadOutcome, ModuleEntry, ModuleSource, ModuleStatus, PurgeResult,
    ReplacePathOutcome, SetPathOutcome, SoftPurgeResult, parse_add_path_reply,
    parse_add_patha_reply, parse_add_pathz_reply, parse_all_loaded_reply, parse_bulk_path_reply,
    parse_clear_cache_reply, parse_del_path_reply, parse_delete_reply, parse_ensure_loaded_reply,
    parse_ensure_modules_loaded_reply, parse_get_mode_reply, parse_get_path_reply,
    parse_is_loaded_reply, parse_load_abs_reply, parse_load_abs2_reply, parse_load_binary_reply,
    parse_load_file_reply, parse_module_status_all_reply, parse_module_status_list_reply,
    parse_module_status_reply, parse_purge_reply, parse_replace_path_reply, parse_set_path_reply,
    parse_soft_purge_reply, parse_where_is_file_reply, parse_which_reply,
};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn atom_term(s: &str) -> Term {
    Term::Atom(Atom::known(s))
}

/// Build a charlist `Term` from a Rust string.
///
/// Accepts full Unicode: codepoints that fit in a `u8` are emitted as
/// `SmallInteger`; wider codepoints are emitted as `Integer` (i32 per
/// `erly-etf`'s `Term` enum).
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
    proper_list(elems)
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
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].module.as_str(), "erlang");
    assert_eq!(result[0].source, ModuleSource::Preloaded);
}

/// `cover_compiled` atom decodes to `CoverCompiled`.
#[test]
fn all_loaded_cover_compiled_atom_decodes() {
    let entry = tuple2(atom_term("mymod"), atom_term("cover_compiled"));
    let term = proper_list(vec![entry]);
    let result = parse_all_loaded_reply(term).unwrap();
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].module.as_str(), "mymod");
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
    let modules: Vec<_> = result.iter().map(|entry| entry.module.as_str()).collect();
    assert_eq!(modules, vec!["kernel", "stdlib", "erlang"]);
    assert_eq!(result[0].source, ModuleSource::File(path_k.to_owned()));
    assert_eq!(result[1].source, ModuleSource::File(path_s.to_owned()));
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
                got: TermDescription::Atom(ref got),
            }) if got == "badrpc"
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
                got: TermDescription::Atom(ref got),
            }) if got == "not_a_tuple"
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
                got: TermDescription::Integer(99),
            })
        ),
        "{result:?}"
    );
}

/// A custom origin atom is preserved as `ModuleSource::Label`: pinned OTP
/// 29.1.2 accepts `code:load_binary(Module, custom_origin, Beam)` and lists
/// `{Module, custom_origin}` in `all_loaded/0`.
#[test]
fn all_loaded_custom_origin_atom_is_preserved_as_label() {
    let entry = tuple2(atom_term("mymod"), atom_term("custom_origin"));
    let term = proper_list(vec![entry]);
    let result = parse_all_loaded_reply(term).unwrap();
    assert_eq!(
        result,
        vec![ModuleEntry {
            module: Atom::known("mymod"),
            source: ModuleSource::Label(Atom::known("custom_origin")),
        }]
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

/// A custom origin atom is preserved as `ModuleSource::Label`: pinned OTP
/// 29.1.2 answers `which/1` with the atom passed to
/// `code:load_binary/3`.
#[test]
fn which_custom_origin_atom_is_preserved_as_label() {
    let result = parse_which_reply(atom_term("custom_origin")).unwrap();
    assert_eq!(
        result,
        Some(ModuleSource::Label(Atom::known("custom_origin")))
    );
}

/// Non-atom / non-list term is `UnexpectedReply` naming the call and the
/// offending term.
#[test]
fn which_integer_is_unexpected_reply() {
    let result = parse_which_reply(Term::SmallInteger(42));
    assert!(
        matches!(
            result,
            Err(CodeError::UnexpectedReply {
                call: "code:which",
                got: TermDescription::Integer(42),
            })
        ),
        "{result:?}"
    );
}

/// Tuple is `UnexpectedReply` naming the call and the offending arity.
#[test]
fn which_tuple_is_unexpected_reply() {
    let t = Term::Tuple(vec![atom_term("ok"), atom_term("bad")]);
    let result = parse_which_reply(t);
    assert!(
        matches!(
            result,
            Err(CodeError::UnexpectedReply {
                call: "code:which",
                got: TermDescription::Tuple(2),
            })
        ),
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

/// Unknown atom -> `UnknownAtomValue` carrying the rejected atom and the
/// call label.
#[test]
fn module_status_unknown_atom_is_error() {
    let result = parse_module_status_reply(atom_term("weird_status"));
    assert!(
        matches!(
            result,
            Err(CodeError::UnknownAtomValue {
                what: "module_status",
                ref value,
                call: "code:module_status",
            }) if value.as_str() == "weird_status"
        ),
        "{result:?}"
    );
}

/// Non-atom -> `UnexpectedReply` naming the call and the offending term.
#[test]
fn module_status_non_atom_is_unexpected_reply() {
    let result = parse_module_status_reply(Term::SmallInteger(0));
    assert!(
        matches!(
            result,
            Err(CodeError::UnexpectedReply {
                call: "code:module_status",
                got: TermDescription::Integer(0),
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
    assert_eq!(
        result,
        vec![
            (Atom::known("mymod"), ModuleStatus::Loaded),
            (Atom::known("othermod"), ModuleStatus::Removed),
        ]
    );
}

/// All four status atoms decode correctly, preserving each entry's name,
/// order, and the complete list extent.
#[test]
fn module_status_list_all_four_status_atoms_decode() {
    let reply = proper_list(vec![
        tuple2(atom_term("a"), atom_term("not_loaded")),
        tuple2(atom_term("b"), atom_term("loaded")),
        tuple2(atom_term("c"), atom_term("modified")),
        tuple2(atom_term("d"), atom_term("removed")),
    ]);
    let result = parse_module_status_list_reply(reply, LIST_CALL).unwrap();
    assert_eq!(
        result,
        vec![
            (Atom::known("a"), ModuleStatus::NotLoaded),
            (Atom::known("b"), ModuleStatus::Loaded),
            (Atom::known("c"), ModuleStatus::Modified),
            (Atom::known("d"), ModuleStatus::Removed),
        ]
    );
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

/// Integer -> `UnexpectedReply` naming the call and the offending term.
#[test]
fn purge_integer_is_unexpected_reply() {
    let result = parse_purge_reply(Term::SmallInteger(1));
    assert!(
        matches!(
            result,
            Err(CodeError::UnexpectedReply {
                call: "code:purge",
                got: TermDescription::Integer(1),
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

/// Integer -> `UnexpectedReply` naming the call and the offending term.
#[test]
fn soft_purge_integer_is_unexpected_reply() {
    let result = parse_soft_purge_reply(Term::SmallInteger(0));
    assert!(
        matches!(
            result,
            Err(CodeError::UnexpectedReply {
                call: "code:soft_purge",
                got: TermDescription::Integer(0),
            })
        ),
        "{result:?}"
    );
}

/// Unknown atom -> `UnexpectedReply` (not `UnknownAtomValue`; the only valid
/// atoms for boolean BIF returns are `true` and `false`), naming the call
/// and the rejected atom.
#[test]
fn soft_purge_unknown_atom_is_unexpected_reply() {
    let result = parse_soft_purge_reply(atom_term("maybe"));
    assert!(
        matches!(
            result,
            Err(CodeError::UnexpectedReply {
                call: "code:soft_purge",
                got: TermDescription::Atom(ref value),
            }) if value.as_str() == "maybe"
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
    assert_eq!(
        result,
        vec![
            (Atom::known("kernel"), ModuleStatus::Loaded),
            (Atom::known("mymod"), ModuleStatus::Modified),
            (Atom::known("oldmod"), ModuleStatus::Removed),
            (Atom::known("gone"), ModuleStatus::NotLoaded),
        ]
    );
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
        module: Atom::known("kernel"),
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
        matches!(
            result,
            Err(CodeError::WrongValueType {
                key: "loaded",
                call: "code:all_loaded",
                got: TermDescription::List { length: 2 },
            })
        ),
        "expected WrongValueType for improper charlist, got {result:?}"
    );
}

fn error_tuple(reason: Term) -> Term {
    Term::Tuple(vec![atom_term("error"), reason])
}

// ---------------------------------------------------------------------------
// add_path / add_patha / add_pathz
// ---------------------------------------------------------------------------

#[test]
fn add_path_true_is_added() {
    assert_eq!(
        parse_add_path_reply(atom_term("true")).unwrap(),
        AddPathOutcome::Added
    );
}

#[test]
fn add_path_bad_directory_error() {
    let result = parse_add_path_reply(error_tuple(atom_term("bad_directory")));
    assert_eq!(result.unwrap(), AddPathOutcome::BadDirectory);
}

#[test]
fn add_path_unknown_error_atom_is_unknown_atom_value() {
    let result = parse_add_path_reply(error_tuple(atom_term("something_else")));
    assert!(
        matches!(
            &result,
            Err(CodeError::UnknownAtomValue {
                what: "add_path_error",
                value,
                call: "code:add_path",
            }) if value.as_str() == "something_else"
        ),
        "{result:?}"
    );
}

#[test]
fn add_path_unexpected_term_is_error() {
    let result = parse_add_path_reply(Term::SmallInteger(1));
    assert!(
        matches!(
            result,
            Err(CodeError::UnexpectedReply {
                call: "code:add_path",
                got: TermDescription::Integer(1),
            })
        ),
        "{result:?}"
    );
}

#[test]
fn add_patha_true_is_added() {
    assert_eq!(
        parse_add_patha_reply(atom_term("true")).unwrap(),
        AddPathOutcome::Added
    );
}

#[test]
fn add_patha_bad_directory_error() {
    let result = parse_add_patha_reply(error_tuple(atom_term("bad_directory")));
    assert_eq!(result.unwrap(), AddPathOutcome::BadDirectory);
}

#[test]
fn add_pathz_true_is_added() {
    assert_eq!(
        parse_add_pathz_reply(atom_term("true")).unwrap(),
        AddPathOutcome::Added
    );
}

#[test]
fn add_pathz_bad_directory_error() {
    let result = parse_add_pathz_reply(error_tuple(atom_term("bad_directory")));
    assert_eq!(result.unwrap(), AddPathOutcome::BadDirectory);
}

/// A `{badrpc, nodedown}` reply surfaces as `BadRpc` with the reason term
/// preserved and the operation-specific call label, for each of the three
/// single-directory add verbs.
#[test]
fn add_path_badrpc_nodedown_returns_bad_rpc() {
    let expected_reason = atom_term("nodedown");
    let reply = Term::Tuple(vec![atom_term("badrpc"), expected_reason.clone()]);
    for (result, expected_call) in [
        (parse_add_path_reply(reply.clone()), "code:add_path"),
        (parse_add_patha_reply(reply.clone()), "code:add_patha"),
        (parse_add_pathz_reply(reply), "code:add_pathz"),
    ] {
        assert!(
            matches!(
                &result,
                Err(CodeError::BadRpc { call, reason })
                    if *call == expected_call && **reason == expected_reason
            ),
            "expected BadRpc for {expected_call} with preserved reason, got {result:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// del_path
// ---------------------------------------------------------------------------

#[test]
fn del_path_true_is_deleted() {
    assert_eq!(
        parse_del_path_reply(atom_term("true")).unwrap(),
        DelPathOutcome::Deleted
    );
}

#[test]
fn del_path_false_is_not_found() {
    assert_eq!(
        parse_del_path_reply(atom_term("false")).unwrap(),
        DelPathOutcome::NotFound
    );
}

#[test]
fn del_path_bad_name_error() {
    let result = parse_del_path_reply(error_tuple(atom_term("bad_name")));
    assert_eq!(result.unwrap(), DelPathOutcome::BadName);
}

#[test]
fn del_path_unknown_error_atom_is_unknown_atom_value() {
    let result = parse_del_path_reply(error_tuple(atom_term("weird")));
    assert!(
        matches!(
            &result,
            Err(CodeError::UnknownAtomValue {
                what: "del_path_error",
                value,
                call: "code:del_path",
            }) if value.as_str() == "weird"
        ),
        "{result:?}"
    );
}

// ---------------------------------------------------------------------------
// set_path
// ---------------------------------------------------------------------------

#[test]
fn set_path_true_is_set() {
    assert_eq!(
        parse_set_path_reply(atom_term("true")).unwrap(),
        SetPathOutcome::Set
    );
}

#[test]
fn set_path_bad_directory_error() {
    let result = parse_set_path_reply(error_tuple(atom_term("bad_directory")));
    assert_eq!(result.unwrap(), SetPathOutcome::BadDirectory);
}

// ---------------------------------------------------------------------------
// replace_path
// ---------------------------------------------------------------------------

#[test]
fn replace_path_true_is_replaced() {
    assert_eq!(
        parse_replace_path_reply(atom_term("true")).unwrap(),
        ReplacePathOutcome::Replaced
    );
}

#[test]
fn replace_path_bad_name_error() {
    let result = parse_replace_path_reply(error_tuple(atom_term("bad_name")));
    assert_eq!(result.unwrap(), ReplacePathOutcome::BadName);
}

#[test]
fn replace_path_bad_directory_error() {
    let result = parse_replace_path_reply(error_tuple(atom_term("bad_directory")));
    assert_eq!(result.unwrap(), ReplacePathOutcome::BadDirectory);
}

#[test]
fn replace_path_badarg_error() {
    let badarg = Term::Tuple(vec![
        atom_term("badarg"),
        proper_list(vec![atom_term("name"), charlist("/dir")]),
    ]);
    let result = parse_replace_path_reply(error_tuple(badarg));
    assert_eq!(result.unwrap(), ReplacePathOutcome::BadArg);
}

#[test]
fn replace_path_unknown_error_atom_is_unknown_atom_value() {
    let result = parse_replace_path_reply(error_tuple(atom_term("weird")));
    assert!(
        matches!(
            &result,
            Err(CodeError::UnknownAtomValue {
                what: "replace_path_error",
                value,
                call: "code:replace_path",
            }) if value.as_str() == "weird"
        ),
        "{result:?}"
    );
}

#[test]
fn replace_path_unknown_tuple_tag_reports_shape() {
    // Proper 2-element payload under an unknown tag, so this test isolates
    // tag validation rather than payload validation.
    let reason = Term::Tuple(vec![
        atom_term("not_badarg"),
        Term::List {
            elements: vec![atom_term("name"), charlist("/dir")],
            tail: Box::new(Term::Nil),
        },
    ]);
    let result = parse_replace_path_reply(error_tuple(reason));

    assert!(matches!(
        result,
        Err(CodeError::WrongValueType {
            key: "reason",
            got: TermDescription::Tuple(2),
            ..
        })
    ));
}

#[test]
fn replace_path_malformed_badarg_tuple_reports_shape() {
    let non_list = Term::Tuple(vec![atom_term("badarg"), Term::Binary(vec![1, 2, 3, 4])]);
    assert!(matches!(
        parse_replace_path_reply(error_tuple(non_list)),
        Err(CodeError::WrongValueType {
            key: "reason",
            got: TermDescription::Tuple(2),
            ..
        })
    ));

    // Two head elements with an improper tail: the 2-element length check
    // alone would accept this, so only proper-list (tail) validation rejects
    // it. Removing tail validation makes this assertion fail red.
    let improper_list = Term::Tuple(vec![
        atom_term("badarg"),
        Term::List {
            elements: vec![atom_term("name"), charlist("/dir")],
            tail: Box::new(atom_term("tail")),
        },
    ]);
    assert!(matches!(
        parse_replace_path_reply(error_tuple(improper_list)),
        Err(CodeError::WrongValueType {
            key: "reason",
            got: TermDescription::Tuple(2),
            ..
        })
    ));

    // OTP emits exactly {badarg, [Name, Dir]}: wrong-length proper lists are
    // rejected too.
    let empty = Term::Tuple(vec![atom_term("badarg"), Term::Nil]);
    assert!(matches!(
        parse_replace_path_reply(error_tuple(empty)),
        Err(CodeError::WrongValueType { key: "reason", .. })
    ));

    let one_element = Term::Tuple(vec![
        atom_term("badarg"),
        proper_list(vec![atom_term("only_one")]),
    ]);
    assert!(matches!(
        parse_replace_path_reply(error_tuple(one_element)),
        Err(CodeError::WrongValueType { key: "reason", .. })
    ));

    let three_elements = Term::Tuple(vec![
        atom_term("badarg"),
        proper_list(vec![atom_term("a"), atom_term("b"), atom_term("c")]),
    ]);
    assert!(matches!(
        parse_replace_path_reply(error_tuple(three_elements)),
        Err(CodeError::WrongValueType { key: "reason", .. })
    ));
}

// ---------------------------------------------------------------------------
// load_file / load_abs / load_abs2 / load_binary / ensure_loaded
// ---------------------------------------------------------------------------

fn module_tuple(m: &str) -> Term {
    Term::Tuple(vec![atom_term("module"), atom_term(m)])
}

#[test]
fn load_file_module_tuple_is_loaded() {
    let result = parse_load_file_reply(module_tuple("oracle_eph")).unwrap();
    assert_eq!(result, LoadOutcome::Loaded(Atom::known("oracle_eph")));
}

#[test]
fn load_file_all_error_reasons_decode() {
    let cases = [
        ("badfile", LoadErrorReason::BadFile),
        ("nofile", LoadErrorReason::NoFile),
        ("not_purged", LoadErrorReason::NotPurged),
        ("on_load_failure", LoadErrorReason::OnLoadFailure),
        ("sticky_directory", LoadErrorReason::StickyDirectory),
    ];
    for (atom, expected) in cases {
        let result = parse_load_file_reply(error_tuple(atom_term(atom))).unwrap();
        assert_eq!(result, LoadOutcome::Failed(expected), "atom {atom}");
    }
}

#[test]
fn load_file_unexpected_term_is_error() {
    let result = parse_load_file_reply(atom_term("true"));
    assert!(
        matches!(
            &result,
            Err(CodeError::UnexpectedReply {
                call: "code:load_file",
                got: TermDescription::Atom(atom),
            }) if atom.as_str() == "true"
        ),
        "{result:?}"
    );
}

#[test]
fn load_file_unknown_error_reason_is_unknown_atom_value() {
    let result = parse_load_file_reply(error_tuple(atom_term("weird_reason")));
    assert!(
        matches!(
            &result,
            Err(CodeError::UnknownAtomValue {
                what: "load_error_reason",
                value,
                call: "code:load_file",
            }) if value.as_str() == "weird_reason"
        ),
        "{result:?}"
    );
}

#[test]
fn load_abs_module_tuple_is_loaded() {
    let result = parse_load_abs_reply(module_tuple("oracle_eph")).unwrap();
    assert_eq!(result, LoadOutcome::Loaded(Atom::known("oracle_eph")));
}

#[test]
fn load_abs2_module_tuple_is_loaded() {
    let result = parse_load_abs2_reply(module_tuple("oracle_eph")).unwrap();
    assert_eq!(result, LoadOutcome::Loaded(Atom::known("oracle_eph")));
}

#[test]
fn load_binary_module_tuple_is_loaded() {
    let result = parse_load_binary_reply(module_tuple("oracle_lb")).unwrap();
    assert_eq!(result, LoadOutcome::Loaded(Atom::known("oracle_lb")));
}

#[test]
fn load_binary_badarg_error() {
    let result = parse_load_binary_reply(error_tuple(atom_term("badarg"))).unwrap();
    assert_eq!(result, LoadOutcome::Failed(LoadErrorReason::BadArg));
}

#[test]
fn ensure_loaded_module_tuple_is_loaded() {
    let result = parse_ensure_loaded_reply(module_tuple("lists")).unwrap();
    assert_eq!(result, LoadOutcome::Loaded(Atom::known("lists")));
}

#[test]
fn ensure_loaded_embedded_error() {
    let result = parse_ensure_loaded_reply(error_tuple(atom_term("embedded"))).unwrap();
    assert_eq!(result, LoadOutcome::Failed(LoadErrorReason::Embedded));
}

// ---------------------------------------------------------------------------
// ensure_modules_loaded
// ---------------------------------------------------------------------------

#[test]
fn ensure_modules_loaded_ok_is_all_loaded() {
    let result = parse_ensure_modules_loaded_reply(atom_term("ok")).unwrap();
    assert_eq!(result, EnsureModulesLoadedOutcome::AllLoaded);
}

#[test]
fn ensure_modules_loaded_error_list_decodes_failures() {
    let failures = proper_list(vec![
        tuple2(atom_term("modx"), atom_term("nofile")),
        tuple2(atom_term("mody"), atom_term("badfile")),
    ]);
    let result = parse_ensure_modules_loaded_reply(error_tuple(failures)).unwrap();
    assert_eq!(
        result,
        EnsureModulesLoadedOutcome::Failed(vec![
            (Atom::known("modx"), LoadErrorReason::NoFile),
            (Atom::known("mody"), LoadErrorReason::BadFile),
        ])
    );
}

#[test]
fn ensure_modules_loaded_empty_error_list_decodes() {
    let result = parse_ensure_modules_loaded_reply(error_tuple(Term::Nil)).unwrap();
    assert_eq!(result, EnsureModulesLoadedOutcome::Failed(vec![]));
}

#[test]
fn ensure_modules_loaded_non_tuple_element_is_wrong_element_type() {
    let failures = proper_list(vec![atom_term("not_a_tuple")]);
    let result = parse_ensure_modules_loaded_reply(error_tuple(failures));
    assert!(
        matches!(
            &result,
            Err(CodeError::WrongElementType {
                call: "code:ensure_modules_loaded",
                got: TermDescription::Atom(atom),
            }) if atom.as_str() == "not_a_tuple"
        ),
        "{result:?}"
    );
}

#[test]
fn ensure_modules_loaded_unexpected_term_is_error() {
    let result = parse_ensure_modules_loaded_reply(Term::SmallInteger(1));
    assert!(
        matches!(
            result,
            Err(CodeError::UnexpectedReply {
                call: "code:ensure_modules_loaded",
                got: TermDescription::Integer(1),
            })
        ),
        "{result:?}"
    );
}

// ---------------------------------------------------------------------------
// delete
// ---------------------------------------------------------------------------

#[test]
fn delete_true_is_deleted() {
    let result = parse_delete_reply(atom_term("true")).unwrap();
    assert_eq!(result, DeleteResult { deleted: true });
}

#[test]
fn delete_false_is_not_deleted() {
    let result = parse_delete_reply(atom_term("false")).unwrap();
    assert_eq!(result, DeleteResult { deleted: false });
}

#[test]
fn delete_unexpected_term_is_error() {
    let result = parse_delete_reply(Term::SmallInteger(1));
    assert!(
        matches!(
            result,
            Err(CodeError::UnexpectedReply {
                call: "code:delete",
                got: TermDescription::Integer(1),
            })
        ),
        "{result:?}"
    );
}

// ---------------------------------------------------------------------------
// where_is_file, is_loaded, bulk path replies, and clear_cache
// ---------------------------------------------------------------------------

#[test]
fn where_is_file_charlist_decodes_path() {
    assert_eq!(
        parse_where_is_file_reply(charlist("/otp/lib/kernel.app")).unwrap(),
        Some("/otp/lib/kernel.app".to_owned())
    );
}

#[test]
fn where_is_file_non_existing_decodes_none() {
    assert_eq!(
        parse_where_is_file_reply(atom_term("non_existing")).unwrap(),
        None
    );
}

#[test]
fn where_is_file_rejects_unknown_atom_and_improper_charlist() {
    // A non-charlist reply value is keyed on the `filename` field with the
    // actual atom named in the diagnostic.
    let first = parse_where_is_file_reply(atom_term("preloaded"));
    assert!(
        matches!(
            &first,
            Err(CodeError::WrongValueType {
                key: "filename",
                call: "code:where_is_file/1",
                got: TermDescription::Atom(atom),
            }) if atom.as_str() == "preloaded"
        ),
        "{first:?}"
    );
    // An improper charlist is rejected with its head length.
    let improper = Term::List {
        elements: vec![Term::SmallInteger(b'x')],
        tail: Box::new(atom_term("tail")),
    };
    assert!(matches!(
        parse_where_is_file_reply(improper),
        Err(CodeError::WrongValueType {
            key: "filename",
            call: "code:where_is_file/1",
            got: TermDescription::List { length: 1 },
        })
    ));
}

#[test]
fn where_is_file_badrpc_preserves_reason() {
    let expected_reason = atom_term("nodedown");
    let reply = tuple2(atom_term("badrpc"), expected_reason.clone());
    assert!(matches!(
        parse_where_is_file_reply(reply),
        Err(CodeError::BadRpc {
            call: "code:where_is_file/1",
            reason,
        }) if *reason == expected_reason
    ));
}

/// The three canonical source shapes; the custom-label shape is covered by
/// `is_loaded_rejects_wrong_tuple_tag_and_preserves_custom_source` below.
#[test]
fn is_loaded_decodes_false_and_standard_source_shapes() {
    assert_eq!(parse_is_loaded_reply(atom_term("false")).unwrap(), None);
    assert_eq!(
        parse_is_loaded_reply(tuple2(atom_term("file"), charlist("/otp/kernel.beam"))).unwrap(),
        Some(ModuleSource::File("/otp/kernel.beam".to_owned()))
    );
    assert_eq!(
        parse_is_loaded_reply(tuple2(atom_term("file"), atom_term("preloaded"))).unwrap(),
        Some(ModuleSource::Preloaded)
    );
    assert_eq!(
        parse_is_loaded_reply(tuple2(atom_term("file"), atom_term("cover_compiled"))).unwrap(),
        Some(ModuleSource::CoverCompiled)
    );
}

#[test]
fn is_loaded_rejects_wrong_tuple_tag_and_preserves_custom_source() {
    assert!(matches!(
        parse_is_loaded_reply(tuple2(atom_term("module"), charlist("/otp/kernel.beam"))),
        Err(CodeError::UnexpectedReply { .. })
    ));
    // A custom origin label travels verbatim inside the `{file, Loaded}`
    // tuple on pinned OTP 29.1.2 (`is_loaded/1` after `load_binary/3`
    // with an atom filename).
    assert_eq!(
        parse_is_loaded_reply(tuple2(atom_term("file"), atom_term("custom_origin"))).unwrap(),
        Some(ModuleSource::Label(Atom::known("custom_origin")))
    );
}

#[test]
fn is_loaded_badrpc_preserves_reason() {
    let expected_reason = atom_term("nodedown");
    let reply = tuple2(atom_term("badrpc"), expected_reason.clone());
    assert!(matches!(
        parse_is_loaded_reply(reply),
        Err(CodeError::BadRpc {
            call: "code:is_loaded/1",
            reason,
        }) if *reason == expected_reason
    ));
}

#[test]
fn bulk_path_reply_accepts_only_ok_and_preserves_call_label() {
    assert!(parse_bulk_path_reply(atom_term("ok"), "code:add_paths/2").is_ok());
    assert!(matches!(
        parse_bulk_path_reply(atom_term("true"), "code:add_pathsa/1"),
        Err(CodeError::UnexpectedReply {
            call: "code:add_pathsa/1",
            got: TermDescription::Atom(atom),
        }) if atom.as_str() == "true"
    ));
    let badrpc = tuple2(atom_term("badrpc"), atom_term("nodedown"));
    assert!(matches!(
        parse_bulk_path_reply(badrpc, "code:del_paths/1"),
        Err(CodeError::BadRpc {
            call: "code:del_paths/1",
            reason,
        }) if *reason == atom_term("nodedown")
    ));
}

#[test]
fn clear_cache_reply_accepts_ok_and_rejects_other_shapes() {
    assert!(parse_clear_cache_reply(atom_term("ok")).is_ok());
    assert!(matches!(
        parse_clear_cache_reply(Term::Nil),
        Err(CodeError::UnexpectedReply {
            call: "code:clear_cache/0",
            got: TermDescription::List { length: 0 },
        })
    ));
    let badrpc = tuple2(atom_term("badrpc"), atom_term("nodedown"));
    assert!(matches!(
        parse_clear_cache_reply(badrpc),
        Err(CodeError::BadRpc {
            call: "code:clear_cache/0",
            reason,
        }) if *reason == atom_term("nodedown")
    ));
}
