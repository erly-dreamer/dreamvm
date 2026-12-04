//! Regression tests for printer round-trip safety.
//!
//! Source literals must preserve their values across a print and parse.

use erly_etf::consult::parse_term;
use erly_etf::{BigInt, EtfFloat, Sign, Term};
use erly_release::appup::{Instruction, from_source_bytes, print_appup, print_instruction};
use erly_symbols::Atom;

fn sym(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).unwrap()
}

#[test]
fn render_apply_with_map_and_bitstring_round_trips() {
    let appup =
        from_source_bytes(br#"{"2", [{"1", [{apply,{m,f,[#{k=><<5:3>>}]}}]}], []}."#).unwrap();
    assert_eq!(
        from_source_bytes(print_appup(&appup).as_bytes()).unwrap(),
        appup
    );
}

#[test]
fn render_apply_with_oversized_bignum_does_not_silently_truncate() {
    // Seventeen base-256 digits exceed the width of a u128.
    let big = BigInt {
        sign: Sign::Positive,
        digits: vec![0xFFu8; 17],
    };
    let instr = Instruction::Apply {
        module: sym("m"),
        function: sym("f"),
        args: vec![Term::BigInt(big)],
    };
    let rendered = print_instruction(&instr);
    assert_eq!(
        parse_term(format!("{rendered}.").as_bytes()).unwrap(),
        parse_term(b"{apply,{m,f,[87112285931760246646623899502532662132735]}}.").unwrap(),
    );
}

#[test]
fn render_deep_apply_argument_on_a_small_stack() {
    let depth = 4096;
    let source = format!(
        "{{\"2\", [{{\"1\", [{{apply,{{m,f,[{}ok{}]}}}}]}}], []}}.",
        "{".repeat(depth),
        "}".repeat(depth)
    );
    let appup = from_source_bytes(source.as_bytes()).unwrap();
    let (rendered, appup) = std::thread::Builder::new()
        .stack_size(128 * 1024)
        .spawn(move || (print_appup(&appup), appup))
        .unwrap()
        .join()
        .unwrap();
    assert_eq!(from_source_bytes(rendered.as_bytes()).unwrap(), appup);
}

#[test]
fn byte_aligned_etf_version_match_is_a_regex() {
    let lookup = |bits| {
        let mut term = parse_term(br#"{"2", [{<<"1">>, []}], []}."#).unwrap();
        if let Term::Tuple(top) = &mut term
            && let Term::List { elements, .. } = &mut top[1]
            && let Term::Tuple(entry) = &mut elements[0]
        {
            entry[0] = Term::BitBinary(erly_etf::BitBinary::new(vec![b'1'], bits).unwrap());
        } else {
            panic!("unexpected appup term");
        }
        erly_release::appup::from_term(term)
    };
    assert_eq!(
        lookup(8).unwrap(),
        from_source_bytes(br#"{"2", [{<<"1">>, []}], []}."#).unwrap()
    );
    assert!(lookup(7).is_err());
}

#[test]
fn render_edited_supervisor_update_preserves_fields() {
    let mut appup =
        from_source_bytes(br#"{"2", [{"1", [{update, m, supervisor}]}], []}."#).unwrap();
    let Instruction::Update(update) = &mut appup.upgrades[0].instructions[0] else {
        panic!("expected update");
    };
    update.dep_modules.push(sym("dependency"));
    assert_eq!(
        from_source_bytes(print_appup(&appup).as_bytes()).unwrap(),
        appup
    );
}

/// Every finite float must print to a literal that re-parses as the
/// bit-identical `Term::Float`.
///
/// Two ways to get this wrong, both of which shipped in this workspace at
/// some point. `Display` alone strips the fraction of a whole-number float,
/// and Erlang scans `1` as an integer, so the re-parse yields
/// `Term::SmallInteger`. `Debug` alone restores the point but switches to
/// exponent notation at the extremes, and Erlang rejects a mantissa with no
/// decimal point (`erl_scan:string("1e16.")` is `{illegal, integer}`), so the
/// re-parse fails outright. The canonical renderer
/// (`erly_etf::push_float_literal`) is `Display` plus a `.0` suffix; this
/// test covers both failure ranges.
#[test]
fn render_float_round_trips_bit_exactly() {
    fn collect_floats(term: &Term, out: &mut Vec<f64>) {
        match term {
            Term::Float(f) => out.push(f.value()),
            Term::List { elements, tail } => {
                for e in elements {
                    collect_floats(e, out);
                }
                collect_floats(tail, out);
            }
            Term::Tuple(elems) => {
                for e in elems {
                    collect_floats(e, out);
                }
            }
            _ => {}
        }
    }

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
        let instr = Instruction::Apply {
            module: sym("m"),
            function: sym("f"),
            args: vec![Term::Float(EtfFloat::try_from(v).expect("finite float"))],
        };
        let rendered = print_instruction(&instr);
        let reparsed = parse_term(format!("{rendered}.").as_bytes()).unwrap_or_else(|e| {
            panic!("float {v:e} rendered as {rendered} does not re-parse: {e}")
        });

        let mut floats = Vec::new();
        collect_floats(&reparsed, &mut floats);
        assert_eq!(
            floats.len(),
            1,
            "float {v:e} rendered as {rendered} re-parsed with no float term: {reparsed:?}"
        );
        assert_eq!(
            floats[0].to_bits(),
            v.to_bits(),
            "float {v:e} rendered as {rendered} re-parsed to {}",
            floats[0]
        );
    }
}

#[test]
fn render_narrow_bignum_does_not_silently_reparse_as_a_small_integer() {
    // A `BigInt` whose magnitude fits in `i32` re-parses as
    // `SmallInteger` / `Integer`, and one carrying a trailing zero digit
    // re-parses with a shorter digit vector. Either way the round trip
    // yields a different `Term` than the one printed. OTP's encoder never
    // emits `SMALL_BIG_EXT` in that range, so the placeholder costs
    // nothing on real input and makes the divergence loud.
    for digits in [vec![1u8], vec![0xFF, 0xFF, 0xFF, 0x7F], vec![1, 0]] {
        for sign in [Sign::Positive, Sign::Negative] {
            let instr = Instruction::Apply {
                module: sym("m"),
                function: sym("f"),
                args: vec![Term::BigInt(BigInt {
                    sign,
                    digits: digits.clone(),
                })],
            };
            let rendered = print_instruction(&instr);
            assert!(
                rendered.contains("@@bignum_narrow@@"),
                "narrow bignum {digits:?}/{sign:?} rendered without the placeholder:\n{rendered}"
            );
            assert!(
                parse_term(rendered.as_bytes()).is_err()
                    && parse_term(format!("{rendered}.").as_bytes()).is_err(),
                "narrow bignum placeholder must not round-trip; got:\n{rendered}"
            );
        }
    }
}

#[test]
fn render_wide_bignum_round_trips() {
    // The complement of the test above: a magnitude past `i32` with a
    // canonical digit vector renders as a plain decimal and must survive
    // the round trip as a `BigInt`.
    let big = BigInt {
        sign: Sign::Positive,
        digits: vec![0x00, 0x00, 0x00, 0x80],
    };
    let instr = Instruction::Apply {
        module: sym("m"),
        function: sym("f"),
        args: vec![Term::BigInt(big)],
    };
    let rendered = print_instruction(&instr);
    assert!(
        rendered.contains("2147483648"),
        "wide bignum should render as a decimal; got:\n{rendered}"
    );
    let reparsed = parse_term(format!("{rendered}.").as_bytes())
        .unwrap_or_else(|e| panic!("wide bignum rendering does not re-parse: {e}\n{rendered}"));
    // The decoded numeric value must land back in the apply argument list
    // unchanged (2147483648 exceeds `i32`, so it re-parses as a `BigInt`).
    let expected = parse_term(b"{apply, {m, f, [2147483648]}}.").unwrap();
    assert_eq!(
        reparsed, expected,
        "wide bignum value changed across the round trip:\n{rendered}"
    );
}

#[test]
fn render_quoting_sensitive_names_round_trip() {
    // Atoms that need quoting (uppercase, space, leading digit, an Erlang
    // reserved word) print single-quoted per `push_atom_name` and must
    // parse back to the same atom values.
    use erly_release::appup::{
        Appup, Change, ModType, PurgeKind, SuspendTimeout, UpdateInstruction, Version,
        VersionMatch, VersionedInstructions,
    };
    for name in ["Foo Bar", "end", "123abc"] {
        let appup = Appup {
            current_vsn: Version("2.0".to_string()),
            upgrades: vec![VersionedInstructions {
                from_or_to: VersionMatch::Exact(Version("1.0".to_string())),
                instructions: vec![Instruction::Update(UpdateInstruction {
                    module: sym(name),
                    mod_type: ModType::Dynamic,
                    timeout: SuspendTimeout::Default,
                    change: Change::Soft,
                    pre_purge: PurgeKind::BrutalPurge,
                    post_purge: PurgeKind::BrutalPurge,
                    dep_modules: vec![],
                })],
            }],
            downgrades: vec![],
        };
        let printed = print_appup(&appup);
        assert_eq!(
            from_source_bytes(printed.as_bytes()).unwrap(),
            appup,
            "quoting-sensitive name {name:?} changed across print -> parse; printed:\n{printed}"
        );
    }
}

#[test]
fn render_improper_list_with_no_elements_emits_valid_syntax() {
    // ETF allows `LIST_EXT` with zero elements and a non-nil tail. The
    // naive rendering `[ | foo]` does not lex. Since an empty list
    // prepended to X is X, printing the tail alone is exact.
    let instr = Instruction::Apply {
        module: sym("m"),
        function: sym("f"),
        args: vec![Term::List {
            elements: vec![],
            tail: Box::new(Term::Atom(sym("foo"))),
        }],
    };
    let rendered = print_instruction(&instr);
    assert!(
        !rendered.contains("[ |"),
        "empty improper list rendered as invalid syntax:\n{rendered}"
    );
    // The tail atom must survive at its exact typed location: the args
    // list carries exactly `foo` as its single element.
    let reparsed = parse_term(format!("{rendered}.").as_bytes())
        .unwrap_or_else(|e| panic!("improper-list rendering does not re-parse: {e}\n{rendered}"));
    assert_eq!(
        reparsed,
        parse_term(br#"{apply, {m, f, [foo]}}."#).expect("expected term shape parses"),
        "tail atom lost or misplaced across the round trip:\n{rendered}"
    );
}
