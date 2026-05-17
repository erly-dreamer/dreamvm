//! Regression tests for printer round-trip safety.
//!
//! These cover renderer paths whose previous output failed to round-trip
//! faithfully: the non-printable-fallback placeholder (must not lex as a
//! valid Erlang term) and the BigInt printer's `u128` shift overflow.

use rizer_appup::{Instruction, print_instruction};
use rizer_erl_term::parse_term;
use rizer_etf::{BigInt, Sign, Term};
use rizer_symbols::Atom;

fn sym(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).unwrap()
}

#[test]
fn render_apply_with_map_arg_does_not_silently_round_trip() {
    // A `Term::Map` cannot appear in well-formed appup source. The
    // previous `<non-printable:map>` placeholder risked re-parsing
    // to a different term shape under more-lenient lexers; the new
    // `@@non_printable_map@@` placeholder is unambiguously invalid.
    let instr = Instruction::Apply {
        module: sym("m"),
        function: sym("f"),
        args: vec![Term::Map(vec![(
            Term::Atom(sym("k")),
            Term::Atom(sym("v")),
        )])],
    };
    let rendered = print_instruction(&instr);
    assert!(
        parse_term(rendered.as_bytes()).is_err()
            && parse_term(format!("{rendered}.").as_bytes()).is_err(),
        "non-printable placeholder must not round-trip; got:\n{rendered}"
    );
}

#[test]
fn render_apply_with_oversized_bignum_does_not_silently_truncate() {
    // 17 little-endian base-256 digits is one past `u128`'s width.
    // The historical printer shifted `(b as u128) << (8 * i)` for
    // `i = 16`, panicking in debug and silently truncating in
    // release. The guard emits an unparseable placeholder instead.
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
    assert!(
        parse_term(rendered.as_bytes()).is_err()
            && parse_term(format!("{rendered}.").as_bytes()).is_err(),
        "oversized bignum placeholder must not round-trip; got:\n{rendered}"
    );
}
