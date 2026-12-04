//! Unit tests: one per `RelupError` variant.
//!
//! Each test constructs a malformed input and asserts the specific error fires.
//! Also covers `HighLevelInstructionInRelup` for every one of the seven
//! appup high-level instruction tags.

use erly_etf::Term;
use erly_release::relup::{
    LowLevelInstruction,
    error::{RelupError, ToplevelDetail, VersionSide},
    from_term,
};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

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

fn minimal_relup(instr: Term) -> Term {
    tuple(vec![
        charlist("1.0"),
        proper_list(vec![tuple(vec![
            charlist("0.9"),
            atom("ok"),
            proper_list(vec![instr]),
        ])]),
        Term::Nil,
    ])
}

// ---------------------------------------------------------------------------
// MalformedToplevel
// ---------------------------------------------------------------------------

#[test]
fn test_toplevel_not_a_tuple() {
    let err = from_term(atom("not_a_tuple")).unwrap_err();
    assert_eq!(
        err,
        RelupError::MalformedToplevel {
            detail: ToplevelDetail::NotATuple,
        }
    );
}

#[test]
fn test_toplevel_bad_arity() {
    let err = from_term(tuple(vec![charlist("1.0"), Term::Nil])).unwrap_err();
    assert_eq!(
        err,
        RelupError::MalformedToplevel {
            detail: ToplevelDetail::BadArity { actual_arity: 2 },
        }
    );
}

#[test]
fn test_toplevel_current_vsn_not_string() {
    // Integer at position 0 instead of a charlist
    let err = from_term(tuple(vec![Term::SmallInteger(42), Term::Nil, Term::Nil])).unwrap_err();
    assert_eq!(
        err,
        RelupError::MalformedToplevel {
            detail: ToplevelDetail::CurrentVsnNotString,
        }
    );
}

#[test]
fn test_toplevel_upgrades_not_list() {
    let err = from_term(tuple(vec![charlist("1.0"), atom("not_a_list"), Term::Nil])).unwrap_err();
    assert_eq!(
        err,
        RelupError::MalformedToplevel {
            detail: ToplevelDetail::UpgradesNotList,
        }
    );
}

#[test]
fn test_toplevel_downgrades_not_list() {
    let err = from_term(tuple(vec![charlist("1.0"), Term::Nil, atom("not_a_list")])).unwrap_err();
    assert_eq!(
        err,
        RelupError::MalformedToplevel {
            detail: ToplevelDetail::DowngradesNotList,
        }
    );
}

// ---------------------------------------------------------------------------
// MalformedVersion
// ---------------------------------------------------------------------------

#[test]
fn test_malformed_version_binary_not_allowed() {
    // Binary is valid in appup but NOT in relup.
    let t = tuple(vec![
        charlist("1.0"),
        proper_list(vec![tuple(vec![
            Term::Binary(b"0.9".to_vec()), // binary where charlist required
            atom("ok"),
            Term::Nil,
        ])]),
        Term::Nil,
    ]);
    let err = from_term(t).unwrap_err();
    assert!(
        matches!(
            err,
            RelupError::MalformedVersion {
                side: VersionSide::Up,
                ..
            }
        ),
        "expected MalformedVersion(Up), got {err:?}"
    );
}

#[test]
fn test_malformed_version_integer() {
    let t = tuple(vec![
        charlist("1.0"),
        proper_list(vec![tuple(vec![
            Term::SmallInteger(42), // integer where charlist required
            atom("ok"),
            Term::Nil,
        ])]),
        Term::Nil,
    ]);
    let err = from_term(t).unwrap_err();
    assert!(
        matches!(
            err,
            RelupError::MalformedVersion {
                side: VersionSide::Up,
                ..
            }
        ),
        "expected MalformedVersion(Up), got {err:?}"
    );
}

#[test]
fn test_malformed_version_down_side() {
    let t = tuple(vec![
        charlist("1.0"),
        Term::Nil,
        proper_list(vec![tuple(vec![
            Term::Binary(b"0.9".to_vec()),
            atom("ok"),
            Term::Nil,
        ])]),
    ]);
    let err = from_term(t).unwrap_err();
    assert!(
        matches!(
            err,
            RelupError::MalformedVersion {
                side: VersionSide::Down,
                ..
            }
        ),
        "expected MalformedVersion(Down), got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// MalformedScriptEntry
// ---------------------------------------------------------------------------

#[test]
fn test_malformed_script_entry_not_tuple() {
    // An atom instead of a tuple in the script list
    let t = tuple(vec![
        charlist("1.0"),
        proper_list(vec![atom("not_a_tuple")]),
        Term::Nil,
    ]);
    let err = from_term(t).unwrap_err();
    assert!(
        matches!(
            err,
            RelupError::MalformedScriptEntry {
                side: VersionSide::Up,
                ..
            }
        ),
        "expected MalformedScriptEntry(Up), got {err:?}"
    );
}

#[test]
fn test_malformed_script_entry_two_tuple() {
    // 2-tuple like appup -- relup requires 3-tuple
    let t = tuple(vec![
        charlist("1.0"),
        proper_list(vec![tuple(vec![
            charlist("0.9"),
            Term::Nil, // missing Descr -- this is a 2-tuple, not 3
        ])]),
        Term::Nil,
    ]);
    let err = from_term(t).unwrap_err();
    assert!(
        matches!(
            err,
            RelupError::MalformedScriptEntry {
                side: VersionSide::Up,
                ..
            }
        ),
        "expected MalformedScriptEntry(Up), got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// UnknownInstructionTag
// ---------------------------------------------------------------------------

#[test]
fn test_unknown_instruction_tag_tuple() {
    let t = minimal_relup(tuple(vec![atom("no_such_instruction"), atom("arg")]));
    let err = from_term(t).unwrap_err();
    assert_eq!(
        err,
        RelupError::UnknownInstructionTag {
            tag: "no_such_instruction".to_string(),
        }
    );
}

#[test]
fn test_unknown_instruction_tag_bare_atom() {
    let t = minimal_relup(atom("no_such_atom"));
    let err = from_term(t).unwrap_err();
    assert_eq!(
        err,
        RelupError::UnknownInstructionTag {
            tag: "no_such_atom".to_string(),
        }
    );
}

// ---------------------------------------------------------------------------
// UnsupportedInScript -- restart / reboot are action-level, not script-level
// ---------------------------------------------------------------------------

/// `restart` is accepted by systools_rc:check_op/1 as a valid action-level
/// atom but release_handler_1:eval/2 never handles it via script eval. The
/// error must be `UnsupportedInScript`, not `UnknownInstructionTag`.
#[test]
fn restart_tag_in_script_returns_unsupported_in_script_error() {
    let t = minimal_relup(atom("restart"));
    let err = from_term(t).unwrap_err();
    assert!(
        matches!(&err, RelupError::UnsupportedInScript { tag, .. } if tag == "restart"),
        "expected UnsupportedInScript {{ tag: \"restart\", .. }}, got {err:?}"
    );
}

/// The bare atom `reboot` follows the same asymmetry as `restart`.
#[test]
fn reboot_tag_in_script_returns_unsupported_in_script_error() {
    let t = minimal_relup(atom("reboot"));
    let err = from_term(t).unwrap_err();
    assert!(
        matches!(&err, RelupError::UnsupportedInScript { tag, .. } if tag == "reboot"),
        "expected UnsupportedInScript {{ tag: \"reboot\", .. }}, got {err:?}"
    );
}

/// A completely fabricated tag must still return `UnknownInstructionTag`, not
/// `UnsupportedInScript`, to preserve the semantic distinction.
#[test]
fn truly_unknown_tag_still_returns_unknown_instruction_tag() {
    let t = minimal_relup(tuple(vec![atom("frobulate"), atom("arg")]));
    let err = from_term(t).unwrap_err();
    assert_eq!(
        err,
        RelupError::UnknownInstructionTag {
            tag: "frobulate".to_string(),
        }
    );
}

// ---------------------------------------------------------------------------
// UnsupportedInstructionShape
// ---------------------------------------------------------------------------

#[test]
fn test_unsupported_shape_load_object_code() {
    // load_object_code expects a 2-tuple; give it a 3-tuple
    let t = minimal_relup(tuple(vec![
        atom("load_object_code"),
        atom("extra_arg_1"),
        atom("extra_arg_2"),
    ]));
    let err = from_term(t).unwrap_err();
    assert!(
        matches!(err, RelupError::UnsupportedInstructionShape { ref tag, .. } if tag == "load_object_code"),
        "expected UnsupportedInstructionShape for load_object_code, got {err:?}"
    );
}

#[test]
fn test_unsupported_shape_purge() {
    let t = minimal_relup(tuple(vec![atom("purge"), Term::Nil, atom("extra")]));
    let err = from_term(t).unwrap_err();
    assert!(
        matches!(err, RelupError::UnsupportedInstructionShape { ref tag, .. } if tag == "purge"),
        "expected UnsupportedInstructionShape for purge, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// BadInstructionField
// ---------------------------------------------------------------------------

#[test]
fn test_bad_instruction_field_purge_kind() {
    let t = minimal_relup(tuple(vec![
        atom("load"),
        tuple(vec![atom("mod_a"), atom("bad_purge"), atom("brutal_purge")]),
    ]));
    let err = from_term(t).unwrap_err();
    assert!(
        matches!(
            err,
            RelupError::BadInstructionField {
                tag: "load",
                field: "pre_purge",
                ..
            }
        ),
        "expected BadInstructionField for load.pre_purge, got {err:?}"
    );
}

#[test]
fn test_bad_instruction_field_suspend_timeout_negative_smallint() {
    // OTP's gen.erl:222 guard accepts zero (`Timeout >= 0`); only negative
    // integers are rejected. SmallInteger is i8, so the boundary case is -1.
    let t = minimal_relup(tuple(vec![
        atom("suspend"),
        proper_list(vec![tuple(vec![atom("mod_a"), Term::Integer(-1)])]),
    ]));
    let err = from_term(t).unwrap_err();
    assert!(
        matches!(
            err,
            RelupError::BadInstructionField {
                tag: "suspend",
                field: "timeout",
                ..
            }
        ),
        "expected BadInstructionField for negative suspend.timeout, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// BadInstructionField -- additional suspend timeout shapes
// ---------------------------------------------------------------------------

#[test]
fn test_bad_instruction_field_suspend_timeout_negative_bigint() {
    use erly_etf::{BigInt, Sign};

    // Negative BigInt timeout: sign == Negative, one digit.
    let neg_big = Term::BigInt(BigInt {
        sign: Sign::Negative,
        digits: vec![1],
    });
    let t = minimal_relup(tuple(vec![
        atom("suspend"),
        proper_list(vec![tuple(vec![atom("mod_a"), neg_big])]),
    ]));
    let err = from_term(t).unwrap_err();
    assert!(
        matches!(
            err,
            RelupError::BadInstructionField {
                tag: "suspend",
                field: "timeout",
                ..
            }
        ),
        "expected BadInstructionField for negative bigint timeout, got {err:?}"
    );
    let detail = match &err {
        RelupError::BadInstructionField { detail, .. } => detail.clone(),
        _ => unreachable!(),
    };
    assert!(
        detail.contains("negative"),
        "detail should mention negative, got: {detail}"
    );
}

// ---------------------------------------------------------------------------
// UnsupportedInstructionShape -- code_change wrong arity
// ---------------------------------------------------------------------------

#[test]
fn test_unsupported_shape_code_change_four_tuple() {
    // code_change accepts 2 or 3 elements; a 4-element tuple is rejected.
    let t = minimal_relup(tuple(vec![
        atom("code_change"),
        Term::Nil,       // targets (arg 1)
        atom("extra_1"), // extra arg 2 -- makes it 4-element total
        atom("extra_2"), // extra arg 3 -- 5-element
    ]));
    let err = from_term(t).unwrap_err();
    match &err {
        RelupError::UnsupportedInstructionShape {
            tag,
            expected_arities,
            actual_arity,
        } => {
            assert_eq!(tag, "code_change");
            assert_eq!(
                *expected_arities,
                &[2u8, 3],
                "code_change accepts arity 2 and 3"
            );
            assert_eq!(*actual_arity, 4);
        }
        _ => panic!("expected UnsupportedInstructionShape for code_change, got {err:?}"),
    }
}

// ---------------------------------------------------------------------------
// BadInstructionField -- code_change unknown mode atom
// ---------------------------------------------------------------------------

#[test]
fn test_bad_instruction_field_code_change_unknown_mode() {
    // OTP's release_handler_1.erl:419-423 catch-all maps non-`up` atoms to
    // `{down, undefined}` at runtime; erly rejects them at parse time and the
    // error detail notes the OTP runtime behaviour so consumers can correlate.
    let t = minimal_relup(tuple(vec![
        atom("code_change"),
        atom("sideways"),
        Term::Nil,
    ]));
    let err = from_term(t).unwrap_err();
    let detail = match &err {
        RelupError::BadInstructionField {
            tag: "code_change",
            field: "mode",
            detail,
        } => detail.clone(),
        other => panic!("expected BadInstructionField for code_change.mode, got {other:?}"),
    };
    assert!(
        detail.contains("rejects them here at parse time"),
        "expected detail to mention parse-time rejection; got: {detail}"
    );
    assert!(
        detail.contains("systools_rc:check_mode/1"),
        "expected detail to cite OTP's systools check_mode; got: {detail}"
    );
}

// ---------------------------------------------------------------------------
// HighLevelInstructionInRelup -- all seven appup high-level tags
// ---------------------------------------------------------------------------

const HIGH_LEVEL_TAGS: &[&str] = &[
    "update",
    "load_module",
    "add_module",
    "delete_module",
    "add_application",
    "remove_application",
    "restart_application",
];

#[test]
fn test_high_level_instruction_update() {
    let t = minimal_relup(tuple(vec![atom("update"), atom("my_mod")]));
    let err = from_term(t).unwrap_err();
    assert_eq!(
        err,
        RelupError::HighLevelInstructionInRelup {
            tag: "update".to_string(),
        }
    );
}

#[test]
fn test_high_level_instruction_load_module() {
    let t = minimal_relup(tuple(vec![atom("load_module"), atom("my_mod")]));
    let err = from_term(t).unwrap_err();
    assert_eq!(
        err,
        RelupError::HighLevelInstructionInRelup {
            tag: "load_module".to_string(),
        }
    );
}

#[test]
fn test_high_level_instruction_add_module() {
    let t = minimal_relup(tuple(vec![atom("add_module"), atom("my_mod")]));
    let err = from_term(t).unwrap_err();
    assert_eq!(
        err,
        RelupError::HighLevelInstructionInRelup {
            tag: "add_module".to_string(),
        }
    );
}

#[test]
fn test_high_level_instruction_delete_module() {
    let t = minimal_relup(tuple(vec![atom("delete_module"), atom("my_mod")]));
    let err = from_term(t).unwrap_err();
    assert_eq!(
        err,
        RelupError::HighLevelInstructionInRelup {
            tag: "delete_module".to_string(),
        }
    );
}

#[test]
fn test_high_level_instruction_add_application() {
    let t = minimal_relup(tuple(vec![atom("add_application"), atom("myapp")]));
    let err = from_term(t).unwrap_err();
    assert_eq!(
        err,
        RelupError::HighLevelInstructionInRelup {
            tag: "add_application".to_string(),
        }
    );
}

#[test]
fn test_high_level_instruction_remove_application() {
    let t = minimal_relup(tuple(vec![atom("remove_application"), atom("myapp")]));
    let err = from_term(t).unwrap_err();
    assert_eq!(
        err,
        RelupError::HighLevelInstructionInRelup {
            tag: "remove_application".to_string(),
        }
    );
}

#[test]
fn test_high_level_instruction_restart_application() {
    let t = minimal_relup(tuple(vec![atom("restart_application"), atom("myapp")]));
    let err = from_term(t).unwrap_err();
    assert_eq!(
        err,
        RelupError::HighLevelInstructionInRelup {
            tag: "restart_application".to_string(),
        }
    );
}

/// Verify all seven tags are covered (meta-test to catch the static slice drifting).
#[test]
fn test_all_seven_high_level_tags_covered() {
    assert_eq!(HIGH_LEVEL_TAGS.len(), 7);
    for &tag in HIGH_LEVEL_TAGS {
        let t = minimal_relup(tuple(vec![atom(tag), atom("arg")]));
        let err = from_term(t).unwrap_err();
        assert!(
            matches!(&err, RelupError::HighLevelInstructionInRelup { tag: t } if t == tag),
            "tag {tag:?} did not fire HighLevelInstructionInRelup, got {err:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// EtfShapeMismatch
// ---------------------------------------------------------------------------

#[test]
fn test_etf_shape_mismatch_non_atom_tag() {
    // A tuple whose first element is an integer, not an atom
    let t = minimal_relup(tuple(vec![Term::SmallInteger(42), atom("arg")]));
    let err = from_term(t).unwrap_err();
    assert!(
        matches!(err, RelupError::EtfShapeMismatch { .. }),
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
    let t = minimal_relup(Term::Tuple(vec![]));
    let err = from_term(t).unwrap_err();
    assert!(
        matches!(err, RelupError::EtfShapeMismatch { .. }),
        "expected EtfShapeMismatch for empty tuple, got {err:?}"
    );
}

#[test]
fn test_etf_shape_mismatch_integer_instruction() {
    let t = minimal_relup(Term::SmallInteger(99));
    let err = from_term(t).unwrap_err();
    assert!(
        matches!(err, RelupError::EtfShapeMismatch { .. }),
        "expected EtfShapeMismatch for integer instruction, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Printer sanity -- not an error test but covers the print path
// ---------------------------------------------------------------------------

#[test]
fn test_print_low_level_instruction_sanity() {
    use erly_release::relup::print_low_level_instruction;
    let instr = LowLevelInstruction::RestartNewEmulator;
    let s = print_low_level_instruction(&instr).expect("RestartNewEmulator is always printable");
    assert_eq!(s, "restart_new_emulator");
}

// ---------------------------------------------------------------------------
// PrintError -- exotic Term variants in Descr / Extra surface a typed error
// ---------------------------------------------------------------------------

#[test]
fn test_print_relup_exotic_descr_surfaces_print_error() {
    use erly_etf::Term;
    use erly_release::relup::{PrintError, Relup, Version, VersionedScript, print_relup};
    use erly_symbols::Pid;

    // Construct a Pid term -- this has no source-level Erlang literal form.
    let node_atom = Atom::from_utf8(b"nonode@nohost").unwrap();
    let pid_term = Term::Pid(Pid::new(node_atom, 1, 0, 0));

    let relup = Relup {
        current_vsn: Version("1.0".to_string()),
        upgrades: vec![VersionedScript {
            from_or_to: Version("0.9".to_string()),
            descr: pid_term,
            instructions: vec![],
        }],
        downgrades: vec![],
    };

    let result = print_relup(&relup);
    assert!(
        result.is_err(),
        "expected PrintError for Pid descr, got Ok: {:?}",
        result.ok()
    );
    let err: PrintError = result.unwrap_err();
    assert_eq!(err.type_name, "pid");
}

/// Maps and bitstrings have source-level Erlang literal forms and must
/// round-trip through a print and re-parse instead of surfacing a
/// `PrintError`.
#[test]
fn test_print_map_and_bitstring_extras_round_trip() {
    use erly_etf::Term;
    use erly_etf::consult::parse_term;
    use erly_release::relup::{CodeChangeMode, LowLevelInstruction, print_low_level_instruction};
    use erly_symbols::Atom;

    let mod_a = Atom::from_utf8(b"mod_a").unwrap();

    let map_extra = Term::Map(vec![(
        Term::Atom(Atom::from_utf8(b"k").unwrap()),
        Term::Tuple(vec![Term::SmallInteger(42)]),
    )]);
    let bitstring_extra = Term::BitBinary(
        erly_etf::BitBinary::new(vec![0b1010_0000], 3).expect("sub-byte bitstring"),
    );
    let export_map_extra =
        parse_term(br#"#{handler => fun erlang:length/1}."#).expect("external fun map parses");

    for extra in [map_extra, bitstring_extra, export_map_extra] {
        let instr = LowLevelInstruction::CodeChange {
            mode: CodeChangeMode::Up,
            targets: vec![(mod_a.clone(), extra.clone())],
        };
        let printed = print_low_level_instruction(&instr)
            .unwrap_or_else(|e| panic!("source-parseable extra must print, got {e}: {extra:?}"));
        let reparsed = parse_term(format!("{printed}.").as_bytes())
            .unwrap_or_else(|e| panic!("rendering does not re-parse: {e}\n{printed}"));
        assert_eq!(
            reparsed,
            code_change_term_shape(&instr, extra),
            "print -> parse must reproduce the extra at its typed location:\n{printed}"
        );
    }
}

/// Rebuild the `{code_change, [{Mod, Extra}]}` term shape the printer
/// emits, for exact comparison against the re-parsed output.
fn code_change_term_shape(instr: &erly_release::relup::LowLevelInstruction, extra: Term) -> Term {
    let erly_release::relup::LowLevelInstruction::CodeChange { targets, .. } = instr else {
        panic!("expected code_change");
    };
    let (module, _) = &targets[0];
    Term::Tuple(vec![
        Term::Atom(Atom::from_utf8(b"code_change").unwrap()),
        Term::List {
            elements: vec![Term::Tuple(vec![Term::Atom(module.clone()), extra])],
            tail: Box::new(Term::Nil),
        },
    ])
}

/// A `Reference` has no source-level Erlang literal form and must surface
/// a `PrintError`.
#[test]
fn test_print_reference_extra_surfaces_print_error() {
    use erly_etf::Term;
    use erly_release::relup::{
        CodeChangeMode, LowLevelInstruction, PrintError, print_low_level_instruction,
    };
    use erly_symbols::Atom;

    let mod_a = Atom::from_utf8(b"mod_a").unwrap();
    let reference_extra =
        Term::Reference(erly_symbols::Ref::new(Atom::known("node"), 1, &[0]).unwrap());

    let instr = LowLevelInstruction::CodeChange {
        mode: CodeChangeMode::Up,
        targets: vec![(mod_a, reference_extra)],
    };

    let result = print_low_level_instruction(&instr);
    assert!(
        result.is_err(),
        "expected PrintError for Reference extra, got Ok: {:?}",
        result.ok()
    );
    let err: PrintError = result.unwrap_err();
    assert_eq!(err.type_name, "reference");
}

// ---------------------------------------------------------------------------
// PrintError -- print correctness: Float decimal point, BigInt overflow,
// improper list with empty elements
// ---------------------------------------------------------------------------

/// Every finite float must print to a literal that re-parses as the
/// bit-identical `Term::Float`.
///
/// Two ways to get this wrong, both of which shipped here at some point.
/// `Display` alone strips the fraction of a whole-number float, and Erlang
/// scans `1` as an integer. `Debug` alone restores the point but switches
/// to exponent notation at the extremes, and Erlang rejects a mantissa
/// with no decimal point. The canonical renderer
/// (`erly_etf::push_float_literal`) is `Display` plus a `.0` suffix; this
/// test covers both failure ranges.
#[test]
fn test_print_float_round_trips_bit_exactly() {
    use erly_etf::consult::parse_term;
    use erly_etf::{EtfFloat, Term};
    use erly_release::relup::{CodeChangeMode, LowLevelInstruction, print_low_level_instruction};
    use erly_symbols::Atom;

    let mod_a = Atom::from_utf8(b"mod_a").unwrap();

    for &v in &[
        1.0_f64,
        0.0_f64,
        -0.0_f64,
        -1.0_f64,
        100.0_f64,
        1.5_f64,
        1e16_f64,
        1e-10_f64,
        5e-324_f64,
        f64::MAX,
        f64::MIN,
    ] {
        let float_extra = Term::Float(EtfFloat::try_from(v).expect("finite float"));
        let instr = LowLevelInstruction::CodeChange {
            mode: CodeChangeMode::Up,
            targets: vec![(mod_a.clone(), float_extra)],
        };
        let printed = print_low_level_instruction(&instr)
            .unwrap_or_else(|e| panic!("print failed for {v:e}: {e}"));

        let reparsed = parse_term(format!("{printed}.").as_bytes())
            .unwrap_or_else(|e| panic!("float {v:e} printed as {printed} does not re-parse: {e}"));
        let Term::Tuple(elems) = &reparsed else {
            panic!("expected a tuple, got {reparsed:?}");
        };
        let Term::List { elements, .. } = &elems[1] else {
            panic!("expected a target list, got {:?}", elems[1]);
        };
        let Term::Tuple(target) = &elements[0] else {
            panic!("expected a target tuple, got {:?}", elements[0]);
        };
        match &target[1] {
            Term::Float(got) => assert_eq!(
                got.value().to_bits(),
                v.to_bits(),
                "float {v:e} printed as {printed} re-parsed to {}",
                got.value()
            ),
            other => panic!("float {v:e} printed as {printed} re-parsed as {other:?}"),
        }
    }
}

/// A `BigInt` wider than a `u128` (more than 16 base-256 digits) prints
/// as its full decimal literal (the consult printer reconstructs the
/// value without a fixed-width accumulator) and re-parses to an equal
/// `BigInt`. An earlier writer accumulated the digits into a `u128` and
/// silently truncated at 16 digits in release builds; the exact round
/// trip below fails if any high-order digit is lost.
#[test]
fn test_print_wide_bignum_does_not_silently_truncate() {
    use erly_etf::consult::parse_term;
    use erly_etf::{BigInt, Sign, Term};
    use erly_release::relup::{CodeChangeMode, LowLevelInstruction, print_low_level_instruction};
    use erly_symbols::Atom;

    let mod_a = Atom::from_utf8(b"mod_a").unwrap();

    // 17 digits: beyond any fixed-width integer.
    let big = Term::BigInt(BigInt {
        sign: Sign::Positive,
        digits: vec![0xFF; 17],
    });
    let instr = LowLevelInstruction::CodeChange {
        mode: CodeChangeMode::Up,
        targets: vec![(mod_a, big.clone())],
    };
    let printed = print_low_level_instruction(&instr).expect("wide BigInt prints");
    let reparsed = parse_term(format!("{printed}.").as_bytes())
        .unwrap_or_else(|e| panic!("wide BigInt rendering does not re-parse: {e}\n{printed}"));
    assert_eq!(
        reparsed,
        code_change_term_shape(&instr, big),
        "print -> parse must reproduce the exact digit vector:\n{printed}"
    );
}

/// A `BigInt` small enough to fit an `i32`, or carrying a non-canonical
/// trailing zero digit, would render as a plain decimal and re-parse as a
/// different `Term` -- `SmallInteger` / `Integer`, or a shorter digit
/// vector. OTP's encoder never emits `SMALL_BIG_EXT` in that range, so
/// `push_term` fails loud rather than narrow.
#[test]
fn test_print_narrow_bigint_surfaces_print_error() {
    use erly_etf::{BigInt, Sign, Term};
    use erly_release::relup::{CodeChangeMode, LowLevelInstruction, print_low_level_instruction};
    use erly_symbols::Atom;

    let mod_a = Atom::from_utf8(b"mod_a").unwrap();

    for digits in [vec![1u8], vec![0xFF, 0xFF, 0xFF, 0x7F], vec![1, 0]] {
        for sign in [Sign::Positive, Sign::Negative] {
            let instr = LowLevelInstruction::CodeChange {
                mode: CodeChangeMode::Up,
                targets: vec![(
                    mod_a.clone(),
                    Term::BigInt(BigInt {
                        sign,
                        digits: digits.clone(),
                    }),
                )],
            };
            let err = print_low_level_instruction(&instr).expect_err(&format!(
                "expected PrintError for narrow BigInt {digits:?}/{sign:?}"
            ));
            assert_eq!(err.type_name, "bigint_narrow");
        }
    }
}

/// The complement: a magnitude past `i32` with a canonical digit vector
/// renders as a plain decimal and re-parses as a `BigInt`.
#[test]
fn test_print_wide_bigint_round_trips() {
    use erly_etf::consult::parse_term;
    use erly_etf::{BigInt, Sign, Term};
    use erly_release::relup::{CodeChangeMode, LowLevelInstruction, print_low_level_instruction};
    use erly_symbols::Atom;

    let mod_a = Atom::from_utf8(b"mod_a").unwrap();
    let instr = LowLevelInstruction::CodeChange {
        mode: CodeChangeMode::Up,
        targets: vec![(
            mod_a,
            Term::BigInt(BigInt {
                sign: Sign::Positive,
                digits: vec![0x00, 0x00, 0x00, 0x80],
            }),
        )],
    };
    let printed = print_low_level_instruction(&instr).expect("wide BigInt prints");
    assert!(
        printed.contains("2147483648"),
        "wide BigInt should render as a decimal; got {printed}"
    );
    parse_term(format!("{printed}.").as_bytes())
        .unwrap_or_else(|e| panic!("wide BigInt rendering does not re-parse: {e}\n{printed}"));
}

/// The term printer keeps pending children on the heap, so printing a
/// deeply nested term cannot exhaust the native stack. Mirrors the appup
/// printer regression of the same shape.
#[test]
fn test_print_deep_code_change_extra_on_a_small_stack() {
    use erly_etf::Term;
    use erly_etf::consult::parse_term;
    use erly_release::relup::{CodeChangeMode, LowLevelInstruction, print_low_level_instruction};
    use erly_symbols::Atom;

    let depth = 4096;
    let source = format!("{}ok{}.", "{".repeat(depth), "}".repeat(depth));
    let extra = parse_term(source.as_bytes()).expect("deep term parses");
    let instr = LowLevelInstruction::CodeChange {
        mode: CodeChangeMode::Up,
        targets: vec![(Atom::from_utf8(b"mod_a").unwrap(), extra)],
    };
    let (printed, instr) = std::thread::Builder::new()
        .stack_size(128 * 1024)
        .spawn(move || (print_low_level_instruction(&instr), instr))
        .expect("spawn small-stack thread")
        .join()
        .expect("printer thread must not crash on a deeply nested term");
    let printed = printed.expect("deep term prints on a small stack");
    let reparsed = parse_term(format!("{printed}.").as_bytes())
        .unwrap_or_else(|e| panic!("deep rendering does not re-parse: {e}\n{printed}"));
    let erly_release::relup::LowLevelInstruction::CodeChange { targets, .. } = &instr else {
        panic!("expected code_change");
    };
    let (module, extra) = &targets[0];
    assert_eq!(
        reparsed,
        Term::Tuple(vec![
            Term::Atom(Atom::from_utf8(b"code_change").unwrap()),
            Term::List {
                elements: vec![Term::Tuple(vec![Term::Atom(module.clone()), extra.clone()])],
                tail: Box::new(Term::Nil),
            },
        ]),
        "deep rendering must round-trip exactly"
    );
}

/// An ETF LIST_EXT with zero elements and a non-nil tail would produce
/// the invalid Erlang syntax `[ | foo]`. The printer must emit just the
/// tail instead (empty list prepended to X is X).
#[test]
fn test_print_improper_list_empty_elements_emits_tail_directly() {
    use erly_etf::Term;
    use erly_release::relup::{CodeChangeMode, LowLevelInstruction, print_low_level_instruction};
    use erly_symbols::Atom;

    let mod_a = Atom::from_utf8(b"mod_a").unwrap();
    let tail_atom = Atom::from_utf8(b"foo").unwrap();

    // LIST_EXT with zero elements, non-nil tail.
    let improper = Term::List {
        elements: vec![],
        tail: Box::new(Term::Atom(tail_atom)),
    };
    let instr = LowLevelInstruction::CodeChange {
        mode: CodeChangeMode::Up,
        targets: vec![(mod_a, improper)],
    };
    let printed = print_low_level_instruction(&instr).expect("printable");
    assert!(
        !printed.contains("[ |"),
        "improper empty-elements list produced invalid syntax: {printed:?}"
    );
    assert!(
        printed.contains("foo"),
        "tail atom 'foo' should appear directly in output: {printed:?}"
    );
}
