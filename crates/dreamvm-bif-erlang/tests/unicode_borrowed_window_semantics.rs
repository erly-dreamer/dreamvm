//! Focused real-CallExt controls for the borrowed Unicode binary window.

use dreamvm_error::Class;
use dreamvm_test_harness::Harness;
use erly_etf::Term;
use erly_symbols::Atom;

const MODULE: &str = "unicode_conv_wrapper";

fn atom(name: &str) -> Term {
    Term::Atom(Atom::from_utf8(name.as_bytes()).expect("valid fixture atom"))
}

fn binary(bytes: &[u8]) -> Term {
    Term::Binary(bytes.to_vec())
}

fn harness() -> Harness {
    let mut harness = Harness::new();
    for fixture in ["otp/binary", "otp/unicode_util", "otp/unicode", MODULE] {
        harness
            .load_fixture(fixture)
            .unwrap_or_else(|error| panic!("{fixture}.beam must load: {error}"));
    }
    harness
}

fn assert_conversion(harness: &Harness, function: &str, input: Term, expected: Term) {
    let result = harness
        .call(MODULE, function, &[input, atom("utf8")])
        .expect_ok();
    let result = dreamvm_etf::owned_to_etf(result)
        .expect("Unicode result must project to the portable ETF shape");
    assert_eq!(result, expected, "unicode_conv_wrapper:{function}");
}

#[test]
fn utf8_error_at_4095_prefix_preserves_exact_rest() {
    let harness = harness();
    let prefix = vec![b'a'; 4_095];
    let mut input = prefix.clone();
    input.extend_from_slice(&[0xe2, 0x28]);
    let expected = Term::Tuple(vec![atom("error"), binary(&prefix), binary(&[0xe2, 0x28])]);

    assert_conversion(&harness, "ctb2", binary(&input), expected);
}

#[test]
fn utf8_incomplete_at_4095_prefix_preserves_exact_rest() {
    let harness = harness();
    let prefix = vec![b'a'; 4_095];
    let mut input = prefix.clone();
    input.extend_from_slice(&[0xe2, 0x82]);
    let expected = Term::Tuple(vec![
        atom("incomplete"),
        binary(&prefix),
        binary(&[0xe2, 0x82]),
    ]);

    assert_conversion(&harness, "ctb2", binary(&input), expected);
}

#[test]
fn utf8_fragmented_binary_leaves_carry_one_scalar() {
    let harness = harness();
    let input = Term::List {
        elements: vec![binary(&[0xe2]), binary(&[0x82]), binary(&[0xac])],
        tail: Box::new(Term::Nil),
    };

    assert_conversion(&harness, "ctb2", input, binary(&[0xe2, 0x82, 0xac]));
}

#[test]
fn unicode_wrong_input_type_raises_badarg() {
    let harness = harness();
    let result = harness.call(MODULE, "ctb2", &[atom("not_chardata"), atom("utf8")]);
    let (class, _, reason, _) = result.expect_exception().into_parts();

    assert_eq!(class, Class::Error, "wrong chardata raises error");
    let reason = dreamvm_etf::owned_to_etf(reason).expect("badarg reason projects to ETF");
    assert_eq!(reason, atom("badarg"));
}

#[test]
fn utf8_list_publication_keeps_all_65_codepoints() {
    let harness = harness();
    let input = Term::Binary(vec![b'a'; 65]);
    let expected = Term::List {
        elements: vec![Term::SmallInteger(b'a'); 65],
        tail: Box::new(Term::Nil),
    };

    assert_conversion(&harness, "ctl2", input, expected);
}

fn char_term(c: char) -> Term {
    let cp = c as u32;
    if cp <= 255 {
        Term::SmallInteger(cp as u8)
    } else {
        Term::Integer(cp as i32)
    }
}

fn assert_call(harness: &Harness, function: &str, input: Term, enc: &str, expected: Term) {
    let result = harness
        .call(MODULE, function, &[input, atom(enc)])
        .expect_ok();
    let result = dreamvm_etf::owned_to_etf(result)
        .expect("Unicode result must project to the portable ETF shape");
    assert_eq!(result, expected, "unicode_conv_wrapper:{function}");
}

#[test]
fn fast_path_empty_binary() {
    let harness = harness();
    assert_call(&harness, "ctb2", binary(b""), "utf8", binary(b""));
    assert_call(&harness, "ctl2", binary(b""), "utf8", Term::Nil);
    assert_call(&harness, "ctl2", binary(b""), "latin1", Term::Nil);
}

#[test]
fn fast_path_ascii_and_multibyte_utf8_binary() {
    let harness = harness();
    let text = "hello 🌍!";
    let bytes = text.as_bytes();
    assert_call(&harness, "ctb2", binary(bytes), "utf8", binary(bytes));

    let codepoints: Vec<Term> = text.chars().map(char_term).collect();
    let expected_list = Term::List {
        elements: codepoints,
        tail: Box::new(Term::Nil),
    };
    assert_call(&harness, "ctl2", binary(bytes), "utf8", expected_list);
}

#[test]
fn fast_path_latin1_high_bytes_to_list() {
    let harness = harness();
    let bytes = &[233u8, 240u8, 255u8];
    let expected_list = Term::List {
        elements: vec![
            Term::SmallInteger(233),
            Term::SmallInteger(240),
            Term::SmallInteger(255),
        ],
        tail: Box::new(Term::Nil),
    };
    assert_call(&harness, "ctl2", binary(bytes), "latin1", expected_list);
}

#[test]
fn invalid_utf8_fallback_to_streaming_trap() {
    let harness = harness();
    let bad_bytes = &[255u8];
    let expected_ctb = Term::Tuple(vec![atom("error"), binary(b""), binary(bad_bytes)]);
    assert_call(&harness, "ctb2", binary(bad_bytes), "utf8", expected_ctb);

    let expected_ctl = Term::Tuple(vec![atom("error"), Term::Nil, binary(bad_bytes)]);
    assert_call(&harness, "ctl2", binary(bad_bytes), "utf8", expected_ctl);
}
