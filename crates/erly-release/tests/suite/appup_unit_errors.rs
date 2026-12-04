//! Unit tests: one constructed term per term-ingress `AppupError` variant.
//!
//! Each test asserts that the specific error variant fires on a
//! hand-crafted malformed input. The goal is that every variant reachable
//! from a constructed `Term` has at least one test that reaches it here;
//! `SourceParse` belongs to source-text ingress and is covered by the
//! source-bytes suite.

use erly_etf::Term;
use erly_release::appup::{AppupError, ToplevelDetail, VersionSide, from_term};
use erly_symbols::Atom;

fn atom(s: &str) -> Term {
    Term::Atom(Atom::from_utf8(s.as_bytes()).unwrap())
}

fn charlist(s: &str) -> Term {
    let elements: Vec<Term> = s.bytes().map(Term::SmallInteger).collect();
    if elements.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements,
            tail: Box::new(Term::Nil),
        }
    }
}

fn proper_list(items: Vec<Term>) -> Term {
    if items.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements: items,
            tail: Box::new(Term::Nil),
        }
    }
}

fn tuple(elems: Vec<Term>) -> Term {
    Term::Tuple(elems)
}

fn valid_appup(instr: Term) -> Term {
    tuple(vec![
        charlist("1.0"),
        proper_list(vec![tuple(vec![charlist("0.9"), proper_list(vec![instr])])]),
        Term::Nil,
    ])
}

// ---------------------------------------------------------------------------
// MalformedToplevel variants
// ---------------------------------------------------------------------------

#[test]
fn test_malformed_toplevel_not_a_tuple() {
    let err = from_term(atom("not_a_tuple")).unwrap_err();
    assert!(
        matches!(
            err,
            AppupError::MalformedToplevel {
                detail: ToplevelDetail::NotATuple
            }
        ),
        "expected NotATuple, got {err:?}"
    );
}

#[test]
fn test_malformed_toplevel_bad_arity_2() {
    let err = from_term(tuple(vec![charlist("1.0"), Term::Nil])).unwrap_err();
    assert!(
        matches!(
            err,
            AppupError::MalformedToplevel {
                detail: ToplevelDetail::BadArity { actual_arity: 2 }
            }
        ),
        "expected BadArity(2), got {err:?}"
    );
}

#[test]
fn test_malformed_toplevel_current_vsn_not_string() {
    // Replace the version string with an integer
    let err = from_term(tuple(vec![Term::Integer(42), Term::Nil, Term::Nil])).unwrap_err();
    assert!(
        matches!(
            err,
            AppupError::MalformedToplevel {
                detail: ToplevelDetail::CurrentVsnNotString
            }
        ),
        "expected CurrentVsnNotString, got {err:?}"
    );
}

#[test]
fn test_malformed_toplevel_upgrades_not_list() {
    let err = from_term(tuple(vec![charlist("1.0"), atom("not_a_list"), Term::Nil])).unwrap_err();
    assert!(
        matches!(
            err,
            AppupError::MalformedToplevel {
                detail: ToplevelDetail::UpgradesNotList
            }
        ),
        "expected UpgradesNotList, got {err:?}"
    );
    // The diagnostic states the proper-list requirement, matching the
    // nested instruction-list wording.
    assert!(
        err.to_string().contains("is not a proper list"),
        "expected 'proper list' in the diagnostic, got: {err}"
    );
}

#[test]
fn test_malformed_toplevel_downgrades_not_list() {
    let err = from_term(tuple(vec![charlist("1.0"), Term::Nil, atom("not_a_list")])).unwrap_err();
    assert!(
        matches!(
            err,
            AppupError::MalformedToplevel {
                detail: ToplevelDetail::DowngradesNotList
            }
        ),
        "expected DowngradesNotList, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// MalformedVersionMatch
// ---------------------------------------------------------------------------

#[test]
fn test_malformed_version_match_not_string_or_binary() {
    // The version match term is an integer instead of string or binary.
    let err = from_term(tuple(vec![
        charlist("1.0"),
        proper_list(vec![tuple(vec![Term::Integer(99), Term::Nil])]),
        Term::Nil,
    ]))
    .unwrap_err();
    assert!(
        matches!(
            err,
            AppupError::MalformedVersionMatch {
                side: VersionSide::Up,
                ..
            }
        ),
        "expected MalformedVersionMatch Up, got {err:?}"
    );
}

#[test]
fn test_malformed_version_match_down_side() {
    let err = from_term(tuple(vec![
        charlist("1.0"),
        Term::Nil,
        proper_list(vec![tuple(vec![Term::Integer(99), Term::Nil])]),
    ]))
    .unwrap_err();
    assert!(
        matches!(
            err,
            AppupError::MalformedVersionMatch {
                side: VersionSide::Down,
                ..
            }
        ),
        "expected MalformedVersionMatch Down, got {err:?}"
    );
}

/// The version-match error names the offending term's type as a bare
/// label. `term_type_name` returns a discriminant label, not a value, so
/// quoting it (Debug formatting) would present a type name as though it
/// were the offending term.
#[test]
fn test_version_match_error_labels_the_type_unquoted() {
    let err = from_term(tuple(vec![
        charlist("1.0"),
        proper_list(vec![tuple(vec![Term::Integer(99), Term::Nil])]),
        Term::Nil,
    ]))
    .unwrap_err();
    match &err {
        AppupError::MalformedVersionMatch {
            side: VersionSide::Up,
            detail,
        } => {
            assert_eq!(
                detail, "expected a string() (charlist) or binary(), found integer",
                "type label must be unquoted, got: {detail:?}"
            );
        }
        other => panic!("expected MalformedVersionMatch Up, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// UnknownInstructionTag
// ---------------------------------------------------------------------------

#[test]
fn test_unknown_bare_atom() {
    let err = from_term(valid_appup(atom("no_such_instruction"))).unwrap_err();
    assert!(
        matches!(err, AppupError::UnknownInstructionTag { ref tag } if tag == "no_such_instruction"),
        "expected UnknownInstructionTag, got {err:?}"
    );
}

#[test]
fn test_unknown_tuple_tag() {
    let err = from_term(valid_appup(tuple(vec![
        atom("future_otp_instruction"),
        atom("mod"),
    ])))
    .unwrap_err();
    assert!(
        matches!(err, AppupError::UnknownInstructionTag { ref tag } if tag == "future_otp_instruction"),
        "expected UnknownInstructionTag, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// UnsupportedInstructionShape
// ---------------------------------------------------------------------------

#[test]
fn test_unsupported_update_5tuple() {
    // 5-tuple `update` is not a supported arity (supported: 2, 3, 4, 6, 7, 8).
    let err = from_term(valid_appup(tuple(vec![
        atom("update"),
        atom("mod"),
        atom("soft"),
        atom("brutal_purge"),
        atom("brutal_purge"),
    ])))
    .unwrap_err();
    match &err {
        AppupError::UnsupportedInstructionShape {
            tag,
            expected_arities,
            actual_arity,
        } => {
            assert_eq!(tag, "update");
            assert_eq!(*actual_arity, 5);
            assert_eq!(
                expected_arities,
                &[2, 3, 4, 6, 7, 8],
                "the reported supported-arity set must cover every accepted update form"
            );
        }
        other => panic!("expected UnsupportedInstructionShape for 5-tuple update, got {other:?}"),
    }
}

#[test]
fn test_unsupported_load_module_arity() {
    // 4-tuple `load_module` is not supported (supported: 2, 3, 5).
    let err = from_term(valid_appup(tuple(vec![
        atom("load_module"),
        atom("mod"),
        atom("brutal_purge"),
        atom("brutal_purge"),
    ])))
    .unwrap_err();
    match &err {
        AppupError::UnsupportedInstructionShape {
            tag,
            expected_arities,
            actual_arity,
        } => {
            assert_eq!(tag, "load_module");
            assert_eq!(*actual_arity, 4);
            assert_eq!(
                expected_arities,
                &[2, 3, 5],
                "the reported supported-arity set must cover every accepted load_module form"
            );
        }
        other => {
            panic!("expected UnsupportedInstructionShape for 4-tuple load_module, got {other:?}")
        }
    }
}

// ---------------------------------------------------------------------------
// BadInstructionField
// ---------------------------------------------------------------------------

#[test]
fn test_bad_purge_kind() {
    // {load_module, mod, not_a_purge_kind, brutal_purge, []}
    let err = from_term(valid_appup(tuple(vec![
        atom("load_module"),
        atom("mod"),
        atom("not_a_purge_kind"),
        atom("brutal_purge"),
        Term::Nil,
    ])))
    .unwrap_err();
    assert!(
        matches!(
            err,
            AppupError::BadInstructionField {
                tag: "load_module",
                field: "pre_purge",
                ..
            }
        ),
        "expected BadInstructionField pre_purge, got {err:?}"
    );
}

#[test]
fn test_bad_mod_type() {
    // {update, mod, not_a_mod_type, default, soft, brutal_purge, brutal_purge, []}
    let err = from_term(valid_appup(tuple(vec![
        atom("update"),
        atom("mod"),
        atom("not_a_mod_type"),
        atom("default"),
        atom("soft"),
        atom("brutal_purge"),
        atom("brutal_purge"),
        Term::Nil,
    ])))
    .unwrap_err();
    assert!(
        matches!(
            err,
            AppupError::BadInstructionField {
                tag: "update",
                field: "mod_type",
                ..
            }
        ),
        "expected BadInstructionField mod_type, got {err:?}"
    );
}

#[test]
fn test_bad_timeout_zero() {
    // Timeout 0 is not valid (must be > 0).
    let err = from_term(valid_appup(tuple(vec![
        atom("update"),
        atom("mod"),
        Term::SmallInteger(0),
        atom("soft"),
        atom("brutal_purge"),
        atom("brutal_purge"),
        Term::Nil,
    ])))
    .unwrap_err();
    assert!(
        matches!(
            err,
            AppupError::BadInstructionField {
                tag: "update",
                field: "timeout",
                ..
            }
        ),
        "expected BadInstructionField timeout, got {err:?}"
    );
}

#[test]
fn test_bad_timeout_bignum_overflow() {
    // 9-byte little-endian bignum is well past u64::MAX. Bignums that
    // overflow u64 surface as BadInstructionField rather than truncating
    // or panicking.
    let big_timeout = Term::BigInt(erly_etf::BigInt {
        sign: erly_etf::Sign::Positive,
        digits: vec![0xFF; 9],
    });
    let err = from_term(valid_appup(tuple(vec![
        atom("update"),
        atom("mod"),
        big_timeout,
        atom("soft"),
        atom("brutal_purge"),
        atom("brutal_purge"),
        Term::Nil,
    ])))
    .unwrap_err();
    assert!(
        matches!(
            err,
            AppupError::BadInstructionField {
                tag: "update",
                field: "timeout",
                ..
            }
        ),
        "expected BadInstructionField timeout overflow, got {err:?}"
    );
}

#[test]
fn test_bad_change_term() {
    // {update, mod, bad_change_atom} -- not supervisor, not soft, not advanced
    let err = from_term(valid_appup(tuple(vec![
        atom("update"),
        atom("mod"),
        atom("not_a_change"),
    ])))
    .unwrap_err();
    // The 3-tuple with an unrecognised atom falls through to BadInstructionField.
    assert!(
        matches!(
            err,
            AppupError::BadInstructionField {
                tag: "update",
                field: "arg3",
                ..
            }
        ),
        "expected BadInstructionField arg3, got {err:?}"
    );
}

#[test]
fn test_bad_application_start_type() {
    let err = from_term(valid_appup(tuple(vec![
        atom("add_application"),
        atom("myapp"),
        atom("bad_type"),
    ])))
    .unwrap_err();
    assert!(
        matches!(
            err,
            AppupError::BadInstructionField {
                tag: "add_application",
                field: "type",
                ..
            }
        ),
        "expected BadInstructionField type, got {err:?}"
    );
}

#[test]
fn test_bad_code_change_mode() {
    let err = from_term(valid_appup(tuple(vec![
        atom("code_change"),
        atom("sideways"),
        Term::Nil,
    ])))
    .unwrap_err();
    assert!(
        matches!(
            err,
            AppupError::BadInstructionField {
                tag: "code_change",
                field: "mode",
                ..
            }
        ),
        "expected BadInstructionField mode, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// EtfShapeMismatch
// ---------------------------------------------------------------------------

#[test]
fn test_etf_shape_mismatch_instruction_not_atom_or_tuple() {
    // An integer where an instruction is expected.
    let err = from_term(valid_appup(Term::Integer(42))).unwrap_err();
    assert!(
        matches!(err, AppupError::EtfShapeMismatch { .. }),
        "expected EtfShapeMismatch, got {err:?}"
    );
    // The diagnostic describes the term shape without framing it as an
    // ETF-decoding problem: the same error fires for consult-parsed source.
    assert!(
        err.to_string().starts_with("term shape mismatch:"),
        "expected 'term shape mismatch' diagnostic, got: {err}"
    );
}

#[test]
fn test_etf_shape_mismatch_empty_tuple() {
    // An empty tuple where an instruction is expected.
    let err = from_term(valid_appup(tuple(vec![]))).unwrap_err();
    assert!(
        matches!(err, AppupError::EtfShapeMismatch { .. }),
        "expected EtfShapeMismatch, got {err:?}"
    );
}

#[test]
fn test_etf_shape_mismatch_non_atom_tag() {
    // A tuple where the first element is not an atom.
    let err = from_term(valid_appup(tuple(vec![Term::Integer(99), atom("mod")]))).unwrap_err();
    assert!(
        matches!(err, AppupError::EtfShapeMismatch { .. }),
        "expected EtfShapeMismatch, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Fix 1: SuspendTimeout::Millis(NonZeroU64) -- zero rejected via Integer path
// ---------------------------------------------------------------------------

#[test]
fn test_bad_timeout_integer_zero() {
    // Term::Integer(0) must surface BadInstructionField with "must be > 0".
    let err = from_term(valid_appup(tuple(vec![
        atom("update"),
        atom("mod"),
        Term::Integer(0),
        atom("soft"),
        atom("brutal_purge"),
        atom("brutal_purge"),
        Term::Nil,
    ])))
    .unwrap_err();
    match &err {
        AppupError::BadInstructionField {
            tag: "update",
            field: "timeout",
            detail,
        } => {
            assert!(
                detail.contains("must be > 0"),
                "expected 'must be > 0' in detail, got: {detail:?}"
            );
        }
        other => panic!("expected BadInstructionField timeout, got {other:?}"),
    }
}

#[test]
fn test_bad_timeout_integer_negative() {
    // Negative integers must also surface BadInstructionField.
    let err = from_term(valid_appup(tuple(vec![
        atom("update"),
        atom("mod"),
        Term::Integer(-1),
        atom("soft"),
        atom("brutal_purge"),
        atom("brutal_purge"),
        Term::Nil,
    ])))
    .unwrap_err();
    assert!(
        matches!(
            err,
            AppupError::BadInstructionField {
                tag: "update",
                field: "timeout",
                ..
            }
        ),
        "expected BadInstructionField timeout for -1, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Fix 2: MalformedInstructionList -- instruction list slot is not a proper list
// ---------------------------------------------------------------------------

#[test]
fn test_malformed_instruction_list_up_side() {
    // The second slot of a versioned entry is an atom, not a list.
    // The version slot is valid; the error must be MalformedInstructionList,
    // NOT MalformedVersionMatch, and its detail must name the entry's
    // version selector so the reader knows which entry failed.
    let err = from_term(tuple(vec![
        charlist("1.0"),
        proper_list(vec![tuple(vec![charlist("0.9"), atom("not_a_list")])]),
        Term::Nil,
    ]))
    .unwrap_err();
    match &err {
        AppupError::MalformedInstructionList {
            side: VersionSide::Up,
            detail,
        } => {
            assert!(
                detail.contains("entry 1"),
                "detail must name the entry position, got: {detail:?}"
            );
            assert!(
                detail.contains("0.9"),
                "detail must name the entry selector, got: {detail:?}"
            );
            assert!(
                detail.contains("proper list"),
                "detail must state the proper-list requirement, got: {detail:?}"
            );
        }
        other => panic!("expected MalformedInstructionList Up, got {other:?}"),
    }
}

#[test]
fn test_malformed_instruction_list_duplicate_selector_names_position() {
    // Two entries share the selector "1"; the diagnostic must name the
    // failing entry's one-based position, which the selector alone cannot.
    let err = from_term(tuple(vec![
        charlist("1.0"),
        proper_list(vec![
            tuple(vec![charlist("1"), proper_list(vec![atom("restart")])]),
            tuple(vec![charlist("1"), atom("not_a_list")]),
        ]),
        Term::Nil,
    ]))
    .unwrap_err();
    match &err {
        AppupError::MalformedInstructionList {
            side: VersionSide::Up,
            detail,
        } => {
            assert!(
                detail.contains("entry 2"),
                "detail must name the second entry, got: {detail:?}"
            );
            assert!(
                detail.contains("(1)"),
                "detail must name the shared selector, got: {detail:?}"
            );
        }
        other => panic!("expected MalformedInstructionList Up, got {other:?}"),
    }
}

#[test]
fn test_malformed_instruction_list_down_side() {
    let err = from_term(tuple(vec![
        charlist("1.0"),
        Term::Nil,
        proper_list(vec![tuple(vec![charlist("0.9"), atom("not_a_list")])]),
    ]))
    .unwrap_err();
    assert!(
        matches!(
            err,
            AppupError::MalformedInstructionList {
                side: VersionSide::Down,
                ..
            }
        ),
        "expected MalformedInstructionList Down, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Fix 3: actual_arity is usize -- verify the type via a 4-tuple toplevel
// ---------------------------------------------------------------------------

#[test]
fn test_bad_arity_4tuple_is_usize() {
    // A 4-element toplevel tuple -- actual_arity must be 4 (as usize).
    let err = from_term(tuple(vec![
        charlist("1.0"),
        Term::Nil,
        Term::Nil,
        atom("extra"),
    ]))
    .unwrap_err();
    match err {
        AppupError::MalformedToplevel {
            detail: ToplevelDetail::BadArity { actual_arity },
        } => {
            assert_eq!(actual_arity, 4usize, "expected usize 4, got {actual_arity}");
        }
        other => panic!("expected BadArity, got {other:?}"),
    }
}
