//! Per-instruction term-level decode tests.
//!
//! Constructs `Term` values directly via the erly-etf API, calls
//! `from_term`, and asserts typed `BootScript` / `BootScriptError` output.

use erly_etf::Term;
use erly_release::boot_script::{ApplyMfa, BootScript, BootScriptError, Instruction, from_term};
use erly_symbols::Atom;

fn atom_term(s: &str) -> Term {
    Term::Atom(Atom::known(s))
}

/// Build a proper list Term from a Vec<Term>.
fn list_term(elements: Vec<Term>) -> Term {
    if elements.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements,
            tail: Box::new(Term::Nil),
        }
    }
}

/// Build a string as a list of codepoints. Mirrors the encoder's mapping:
/// codepoints <= 255 use `SmallInteger`, larger codepoints use `Integer`.
/// The `c as u8` shortcut would silently truncate non-ASCII.
fn str_term(s: &str) -> Term {
    if s.is_empty() {
        return Term::Nil;
    }
    let elements: Vec<Term> = s
        .chars()
        .map(|c| {
            let cp = c as u32;
            if cp <= 255 {
                Term::SmallInteger(cp as u8)
            } else {
                Term::Integer(cp as i32)
            }
        })
        .collect();
    Term::List {
        elements,
        tail: Box::new(Term::Nil),
    }
}

/// Build the canonical `{script, {Name, Vsn}, Instructions}` 3-tuple.
fn script_term(name: &str, vsn: &str, insts: Vec<Term>) -> Term {
    Term::Tuple(vec![
        atom_term("script"),
        Term::Tuple(vec![str_term(name), str_term(vsn)]),
        list_term(insts),
    ])
}

// ---------------------------------------------------------------------------
// Happy-path: each instruction variant
// ---------------------------------------------------------------------------

#[test]
fn decode_preloaded() {
    let insts = vec![Term::Tuple(vec![
        atom_term("preLoaded"),
        list_term(vec![atom_term("erlang"), atom_term("erts_internal")]),
    ])];
    let term = script_term("test", "1.0", insts);
    let script = from_term(term).unwrap();

    assert_eq!(script.name, "test");
    assert_eq!(script.vsn, "1.0");
    assert_eq!(
        script.instructions,
        vec![Instruction::PreLoaded(vec![
            Atom::known("erlang"),
            Atom::known("erts_internal")
        ])]
    );
}

#[test]
fn decode_progress() {
    let insts = vec![Term::Tuple(vec![
        atom_term("progress"),
        atom_term("preloaded"),
    ])];
    let term = script_term("test", "1.0", insts);
    let script = from_term(term).unwrap();

    assert_eq!(
        script.instructions,
        vec![Instruction::Progress(Term::Atom(Atom::known("preloaded")))]
    );
}

/// OTP's `eval_script` does not restrict `{progress, Info}` to atoms --
/// `ProvidedStatus` is typed as `term()` in `init:get_status/0`.
/// A non-atom progress info must decode successfully, not yield
/// `InstructionShape`.
#[test]
fn decode_progress_non_atom_info() {
    let insts = vec![Term::Tuple(vec![
        atom_term("progress"),
        Term::SmallInteger(42),
    ])];
    let term = script_term("test", "1.0", insts);
    let script = from_term(term).unwrap();
    assert_eq!(
        script.instructions,
        vec![Instruction::Progress(Term::SmallInteger(42))]
    );
}

#[test]
fn decode_path() {
    let path_entry = list_term(
        "$ROOT/lib/kernel/ebin"
            .chars()
            .map(|c| Term::SmallInteger(c as u8))
            .collect(),
    );
    let insts = vec![Term::Tuple(vec![
        atom_term("path"),
        list_term(vec![path_entry]),
    ])];
    let term = script_term("test", "1.0", insts);
    let script = from_term(term).unwrap();

    assert_eq!(
        script.instructions,
        vec![Instruction::Path(vec!["$ROOT/lib/kernel/ebin".to_string()])]
    );
}

/// OTP's `init:fix_path/2` accepts atom path entries and converts them
/// with `atom_to_list/1`, so a boot producer may legitimately hand the
/// decoder an atom where a string is conventional.
#[test]
fn decode_path_accepts_atom_entries_like_otp_init() {
    let insts = vec![Term::Tuple(vec![
        atom_term("path"),
        list_term(vec![atom_term("kernel"), str_term("$ROOT/lib/kernel/ebin")]),
    ])];
    let term = script_term("test", "1.0", insts);
    let script = from_term(term).unwrap();

    assert_eq!(
        script.instructions,
        vec![Instruction::Path(vec![
            "kernel".to_string(),
            "$ROOT/lib/kernel/ebin".to_string(),
        ])]
    );
}

#[test]
fn decode_prim_load() {
    let insts = vec![Term::Tuple(vec![
        atom_term("primLoad"),
        list_term(vec![atom_term("kernel"), atom_term("stdlib")]),
    ])];
    let term = script_term("test", "1.0", insts);
    let script = from_term(term).unwrap();

    assert_eq!(
        script.instructions,
        vec![Instruction::PrimLoad(vec![
            Atom::known("kernel"),
            Atom::known("stdlib")
        ])]
    );
}

#[test]
fn decode_kernel_load_completed() {
    let insts = vec![Term::Tuple(vec![atom_term("kernel_load_completed")])];
    let term = script_term("test", "1.0", insts);
    let script = from_term(term).unwrap();

    assert_eq!(script.instructions, vec![Instruction::KernelLoadCompleted]);
}

#[test]
fn decode_kernel_process() {
    let mfa = Term::Tuple(vec![
        atom_term("kernel"),
        atom_term("start"),
        list_term(vec![atom_term("normal"), Term::Nil]),
    ]);
    let insts = vec![Term::Tuple(vec![
        atom_term("kernelProcess"),
        atom_term("application_controller"),
        mfa,
    ])];
    let term = script_term("test", "1.0", insts);
    let script = from_term(term).unwrap();

    assert_eq!(
        script.instructions,
        vec![Instruction::KernelProcess {
            server: Atom::known("application_controller"),
            mfa: ApplyMfa {
                module: Atom::known("kernel"),
                function: Atom::known("start"),
                args: vec![atom_term("normal"), Term::Nil],
            }
        }]
    );
}

#[test]
fn decode_apply() {
    let mfa = Term::Tuple(vec![
        atom_term("application"),
        atom_term("start_boot"),
        list_term(vec![atom_term("kernel"), atom_term("permanent")]),
    ]);
    let insts = vec![Term::Tuple(vec![atom_term("apply"), mfa])];
    let term = script_term("test", "1.0", insts);
    let script = from_term(term).unwrap();

    assert_eq!(
        script.instructions,
        vec![Instruction::Apply(ApplyMfa {
            module: Atom::known("application"),
            function: Atom::known("start_boot"),
            args: vec![atom_term("kernel"), atom_term("permanent")],
        })]
    );
}

// ---------------------------------------------------------------------------
// Empty instructions list
// ---------------------------------------------------------------------------

#[test]
fn decode_empty_instructions() {
    let term = script_term("Erlang/OTP", "27", vec![]);
    let script = from_term(term).unwrap();
    assert!(script.instructions.is_empty());
    assert_eq!(script.name, "Erlang/OTP");
}

// ---------------------------------------------------------------------------
// Multi-arg MFA
// ---------------------------------------------------------------------------

#[test]
fn decode_multi_arg_mfa() {
    let mfa = Term::Tuple(vec![
        atom_term("user_drv"),
        atom_term("start"),
        list_term(vec![Term::SmallInteger(42), atom_term("foo"), Term::Nil]),
    ]);
    let insts = vec![Term::Tuple(vec![atom_term("apply"), mfa])];
    let term = script_term("test", "1.0", insts);
    let script = from_term(term).unwrap();

    // The complete MFA identity and the full ordered argument vector must
    // survive the decode.
    assert_eq!(
        script.instructions,
        vec![Instruction::Apply(ApplyMfa {
            module: Atom::known("user_drv"),
            function: Atom::known("start"),
            args: vec![Term::SmallInteger(42), atom_term("foo"), Term::Nil],
        })]
    );
}

// ---------------------------------------------------------------------------
// UTF-8 strings in Name/Vsn (multi-codepoint)
// ---------------------------------------------------------------------------

#[test]
fn decode_unicode_name() {
    // Build "cafe\u{0301}", the DECOMPOSED form of café: 'c','a','f','e'
    // followed by U+0301 (combining acute). This is a codepoint-sequence
    // preservation check; the decoder must not normalize it to the
    // precomposed U+00E9 scalar.
    let elements: Vec<Term> = "cafe\u{0301}"
        .chars()
        .map(|c| {
            let cp = c as u32;
            if cp <= 255 {
                Term::SmallInteger(cp as u8)
            } else {
                Term::Integer(cp as i32)
            }
        })
        .collect();
    let name_term = Term::List {
        elements,
        tail: Box::new(Term::Nil),
    };
    let term = Term::Tuple(vec![
        atom_term("script"),
        Term::Tuple(vec![name_term, str_term("1.0")]),
        Term::Nil,
    ]);
    let script = from_term(term).unwrap();
    assert_eq!(script.name, "cafe\u{0301}");
}

// ---------------------------------------------------------------------------
// Integer-codepoint list encodings of path entries decode identically
// ---------------------------------------------------------------------------

#[test]
fn decode_path_smallint_list_same_as_integer_list() {
    // Term-level equivalence: a path entry built as a list of
    // `SmallInteger` codepoints (the term shape ETF `STRING_EXT` normalises
    // to in erly-etf) must decode the same as the equivalent list of
    // `Integer` codepoints (the other valid wire shape). Wire-level
    // STRING_EXT/LIST_EXT decoding belongs to erly-etf; this checks the
    // decoder's behaviour over the two decoded term shapes.
    let path_str = "$ROOT/lib/kernel/ebin";

    // SmallInteger list (what STRING_EXT normalises to in erly-etf)
    let small_int_list = list_term(
        path_str
            .chars()
            .map(|c| Term::SmallInteger(c as u8))
            .collect(),
    );
    let insts_a = vec![Term::Tuple(vec![
        atom_term("path"),
        list_term(vec![small_int_list]),
    ])];
    let term_a = script_term("t", "1", insts_a);
    let script_a = from_term(term_a).unwrap();

    // Integer list (the other valid wire shape)
    let int_list = list_term(path_str.chars().map(|c| Term::Integer(c as i32)).collect());
    let insts_b = vec![Term::Tuple(vec![
        atom_term("path"),
        list_term(vec![int_list]),
    ])];
    let term_b = script_term("t", "1", insts_b);
    let script_b = from_term(term_b).unwrap();

    assert_eq!(script_a.instructions, script_b.instructions);
}

// ---------------------------------------------------------------------------
// Error variants
// ---------------------------------------------------------------------------

#[test]
fn error_not_script_tuple_wrong_tag() {
    let term = Term::Tuple(vec![
        atom_term("wrong_tag"),
        Term::Tuple(vec![str_term("n"), str_term("v")]),
        Term::Nil,
    ]);
    let err = from_term(term).unwrap_err();
    assert!(matches!(err, BootScriptError::NotScriptTuple { .. }));
}

#[test]
fn error_not_script_tuple_not_3_tuple() {
    let term = Term::Tuple(vec![atom_term("script")]);
    let err = from_term(term).unwrap_err();
    assert!(matches!(err, BootScriptError::NotScriptTuple { .. }));
}

#[test]
fn error_not_script_tuple_atom_input() {
    let term = atom_term("not_a_tuple");
    let err = from_term(term).unwrap_err();
    assert!(matches!(err, BootScriptError::NotScriptTuple { .. }));
}

#[test]
fn error_bad_identifier_not_2_tuple() {
    let term = Term::Tuple(vec![
        atom_term("script"),
        Term::Tuple(vec![str_term("only_name")]),
        Term::Nil,
    ]);
    let err = from_term(term).unwrap_err();
    match err {
        BootScriptError::BadIdentifier { got, .. } => {
            assert!(
                matches!(got, erly_etf::TermDescription::Tuple(1)),
                "expected Tuple/1 description for 1-tuple identifier, got {got}"
            );
        }
        _ => panic!("expected BadIdentifier, got different error"),
    }
}

#[test]
fn error_bad_identifier_name_not_string() {
    let term = Term::Tuple(vec![
        atom_term("script"),
        Term::Tuple(vec![Term::SmallInteger(42), str_term("1.0")]),
        Term::Nil,
    ]);
    let err = from_term(term).unwrap_err();
    match err {
        BootScriptError::BadIdentifier { got, .. } => {
            assert!(
                matches!(got, erly_etf::TermDescription::Integer(42)),
                "expected Integer description for non-string Name slot, got {got}"
            );
        }
        _ => panic!("expected BadIdentifier, got different error"),
    }
}

#[test]
fn error_bad_identifier_vsn_not_string() {
    // The Vsn slot is not a string. The third call site in decode_identifier
    // must populate `got` with the offending term's TermDescription.
    let term = Term::Tuple(vec![
        atom_term("script"),
        Term::Tuple(vec![str_term("app"), Term::SmallInteger(7)]),
        Term::Nil,
    ]);
    let err = from_term(term).unwrap_err();
    match err {
        BootScriptError::BadIdentifier { got, .. } => {
            assert!(
                matches!(got, erly_etf::TermDescription::Integer(7)),
                "expected Integer description for non-string Vsn slot, got {got}"
            );
        }
        _ => panic!("expected BadIdentifier, got different error"),
    }
}

#[test]
fn error_instructions_not_list() {
    let term = Term::Tuple(vec![
        atom_term("script"),
        Term::Tuple(vec![str_term("n"), str_term("v")]),
        atom_term("not_a_list"),
    ]);
    let err = from_term(term).unwrap_err();
    match err {
        BootScriptError::InstructionsNotList { got } => {
            // The sibling identifier error cases pin their captured
            // descriptions; the instruction-list case pins its own.
            assert_eq!(
                got,
                erly_etf::TermDescription::Atom("not_a_list".to_string()),
                "expected the offending atom in `got`, got {got}"
            );
        }
        other => panic!("expected InstructionsNotList, got {other:?}"),
    }
}

#[test]
fn error_unknown_instruction() {
    let insts = vec![Term::Tuple(vec![atom_term("unknownTag"), Term::Nil])];
    let term = script_term("t", "1", insts);
    let err = from_term(term).unwrap_err();
    assert!(
        matches!(err, BootScriptError::UnknownInstruction { tag } if tag.as_str() == "unknownTag")
    );
}

#[test]
fn error_instruction_shape_prim_load_not_list() {
    let insts = vec![Term::Tuple(vec![
        atom_term("primLoad"),
        atom_term("not_a_list"),
    ])];
    let term = script_term("t", "1", insts);
    let err = from_term(term).unwrap_err();
    match err {
        BootScriptError::InstructionShape { tag, field, got } => {
            assert_eq!(tag, "primLoad", "instruction tag carried");
            assert_eq!(field, "payload", "failing slot named");
            assert!(
                matches!(got, erly_etf::TermDescription::Atom(ref a) if a == "not_a_list"),
                "offending term described, got {got}"
            );
        }
        other => panic!("expected InstructionShape, got {other:?}"),
    }
}

#[test]
fn error_instruction_shape_kernel_process_wrong_arity() {
    // Missing MFA field -- only 2 elements instead of 3.
    let insts = vec![Term::Tuple(vec![
        atom_term("kernelProcess"),
        atom_term("ac"),
    ])];
    let term = script_term("t", "1", insts);
    let err = from_term(term).unwrap_err();
    match err {
        BootScriptError::InstructionShape { tag, field, got } => {
            assert_eq!(tag, "kernelProcess", "instruction tag carried");
            assert_eq!(field, "payload", "failing slot named");
            assert!(
                matches!(got, erly_etf::TermDescription::Tuple(2)),
                "2-tuple described, got {got}"
            );
        }
        other => panic!("expected InstructionShape, got {other:?}"),
    }
}

/// An MFA-internal failure must carry the failing field role alongside the
/// instruction tag, in the typed variant and in its Display output, so
/// `{apply, {42, start, []}}` reports the module slot rather than a bare
/// payload shape.
#[test]
fn error_instruction_shape_names_the_mfa_field() {
    let cases = [
        (
            Term::Tuple(vec![
                Term::SmallInteger(42),
                atom_term("start"),
                list_term(vec![atom_term("normal")]),
            ]),
            "mfa module",
        ),
        (
            Term::Tuple(vec![
                atom_term("user_drv"),
                Term::SmallInteger(42),
                list_term(vec![atom_term("normal")]),
            ]),
            "mfa function",
        ),
        (
            Term::Tuple(vec![
                atom_term("user_drv"),
                atom_term("start"),
                Term::SmallInteger(42),
            ]),
            "mfa args",
        ),
    ];

    for (mfa, field) in cases {
        let insts = vec![Term::Tuple(vec![atom_term("apply"), mfa])];
        let term = script_term("t", "1", insts);
        let err = from_term(term).unwrap_err();
        let displayed = err.to_string();
        match err {
            BootScriptError::InstructionShape {
                tag,
                field: slot,
                got,
            } => {
                assert_eq!(tag, "apply", "instruction tag carried");
                assert_eq!(slot, field, "failing MFA slot named");
                assert!(
                    matches!(got, erly_etf::TermDescription::Integer(42)),
                    "offending term described, got {got}"
                );
            }
            other => panic!("expected InstructionShape, got {other:?}"),
        }
        // The Display must render the slot name too, so a reader of the
        // message alone can tell which MFA slot was rejected.
        assert_eq!(
            displayed,
            format!("instruction `apply` has wrong payload shape ({field}): integer 42"),
            "display must name the failing slot"
        );
    }
}

/// A charlist carrying a non-integer element must report the offending
/// element itself, not just the enclosing list: `{script, {[bad], "1"}, []}`
/// names `atom bad` in the identifier error, and a malformed path entry
/// names its element in the instruction-shape error.
#[test]
fn error_malformed_charlist_reports_the_offending_element() {
    let bad_charlist = list_term(vec![atom_term("bad")]);

    let name_err = from_term(Term::Tuple(vec![
        atom_term("script"),
        Term::Tuple(vec![bad_charlist.clone(), str_term("1")]),
        Term::Nil,
    ]))
    .unwrap_err();
    match name_err {
        BootScriptError::BadIdentifier { detail, got } => {
            assert!(
                detail.starts_with("Name slot"),
                "name slot named in detail, got: {detail}"
            );
            assert_eq!(
                got,
                erly_etf::TermDescription::Atom("bad".to_string()),
                "offending element described, got {got}"
            );
        }
        other => panic!("expected BadIdentifier, got {other:?}"),
    }

    let vsn_err = from_term(Term::Tuple(vec![
        atom_term("script"),
        Term::Tuple(vec![str_term("app"), bad_charlist.clone()]),
        Term::Nil,
    ]))
    .unwrap_err();
    match vsn_err {
        BootScriptError::BadIdentifier { detail, got } => {
            assert!(
                detail.starts_with("Vsn slot"),
                "vsn slot named in detail, got: {detail}"
            );
            assert_eq!(
                got,
                erly_etf::TermDescription::Atom("bad".to_string()),
                "offending element described, got {got}"
            );
        }
        other => panic!("expected BadIdentifier, got {other:?}"),
    }

    let path_err = from_term(script_term(
        "t",
        "1",
        vec![Term::Tuple(vec![
            atom_term("path"),
            list_term(vec![bad_charlist]),
        ])],
    ))
    .unwrap_err();
    match path_err {
        BootScriptError::InstructionShape { tag, field, got } => {
            assert_eq!(tag, "path", "instruction tag carried");
            assert_eq!(field, "entry", "failing path entry named");
            assert_eq!(
                got,
                erly_etf::TermDescription::Atom("bad".to_string()),
                "offending element described, got {got}"
            );
        }
        other => panic!("expected InstructionShape, got {other:?}"),
    }
}

#[test]
fn error_decode_bytes_invalid_etf() {
    let err = erly_release::boot_script::parse_bytes(&[0xFF, 0xFE]).unwrap_err();
    assert!(matches!(err, BootScriptError::DecodeBytes(_)));
}

// ---------------------------------------------------------------------------
// All-instructions script
// ---------------------------------------------------------------------------

#[test]
fn decode_all_seven_instructions() {
    let insts = vec![
        Term::Tuple(vec![
            atom_term("preLoaded"),
            list_term(vec![atom_term("erlang")]),
        ]),
        Term::Tuple(vec![atom_term("progress"), atom_term("preloaded")]),
        Term::Tuple(vec![
            atom_term("path"),
            list_term(vec![str_term("$ROOT/lib")]),
        ]),
        Term::Tuple(vec![
            atom_term("primLoad"),
            list_term(vec![atom_term("kernel")]),
        ]),
        Term::Tuple(vec![atom_term("kernel_load_completed")]),
        Term::Tuple(vec![
            atom_term("kernelProcess"),
            atom_term("application_controller"),
            Term::Tuple(vec![
                atom_term("kernel"),
                atom_term("start"),
                list_term(vec![atom_term("normal"), Term::Nil]),
            ]),
        ]),
        Term::Tuple(vec![
            atom_term("apply"),
            Term::Tuple(vec![
                atom_term("application"),
                atom_term("start_boot"),
                list_term(vec![atom_term("kernel"), atom_term("permanent")]),
            ]),
        ]),
    ];
    let term = script_term("Erlang/OTP", "27", insts);
    let script = from_term(term).unwrap();
    // The seven instructions decode in source order with their full values.
    assert_eq!(
        script.instructions,
        vec![
            Instruction::PreLoaded(vec![Atom::known("erlang")]),
            Instruction::Progress(atom_term("preloaded")),
            Instruction::Path(vec!["$ROOT/lib".to_string()]),
            Instruction::PrimLoad(vec![Atom::known("kernel")]),
            Instruction::KernelLoadCompleted,
            Instruction::KernelProcess {
                server: Atom::known("application_controller"),
                mfa: ApplyMfa {
                    module: Atom::known("kernel"),
                    function: Atom::known("start"),
                    args: vec![atom_term("normal"), Term::Nil],
                }
            },
            Instruction::Apply(ApplyMfa {
                module: Atom::known("application"),
                function: Atom::known("start_boot"),
                args: vec![atom_term("kernel"), atom_term("permanent")],
            }),
        ]
    );
}

// ---------------------------------------------------------------------------
// Erlang/OTP name round-trips correctly (slash in string)
// ---------------------------------------------------------------------------

#[test]
fn decode_name_with_slash() {
    let term = script_term("Erlang/OTP", "27.0.1", vec![]);
    let script = from_term(term).unwrap();
    assert_eq!(script.name, "Erlang/OTP");
    assert_eq!(script.vsn, "27.0.1");
}

// ---------------------------------------------------------------------------
// parse_bytes with a minimal valid boot file
// ---------------------------------------------------------------------------

#[test]
fn parse_bytes_minimal_valid() {
    let script = BootScript {
        name: "test".to_string(),
        vsn: "1.0".to_string(),
        instructions: vec![],
    };
    let bytes = erly_release::boot_script::encode_bytes(&script);
    let parsed = erly_release::boot_script::parse_bytes(&bytes).unwrap();
    // Byte round trip of the complete typed value, empty list included.
    assert_eq!(parsed, script);
}
