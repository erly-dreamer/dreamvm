//! `jiffy:decode/2` and `jiffy:encode/1` through the selected scheduler.
//!
//! The expected values were recorded from the real jiffy 2.0.1 NIF built
//! against the pinned OTP. The parser itself is replayed against a much larger
//! recording in `dreamvm-bif-jiffy`; these tests prove the continuation builds
//! the same terms inside a running VM.

use dreamvm_test_harness::{CallResult, Harness};
use erly_etf::{BigInt, EtfFloat, Export, Sign, Term};
use erly_symbols::Atom;

fn harness() -> Harness {
    let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
    let mut harness = Harness::new();
    harness
        .load_fixture("fun_call_test")
        .expect("load real apply wrapper");
    harness
}

fn call(harness: &Harness, function: &str, args: &[Term]) -> CallResult {
    harness.call(
        "fun_call_test",
        "apply_local",
        &[
            Term::Export(Export {
                module: Atom::known("jiffy"),
                function: Atom::from_utf8(function.as_bytes()).expect("function atom"),
                arity: u8::try_from(args.len()).expect("BIF arity"),
            }),
            list(args.to_vec()),
        ],
    )
}

fn decode(harness: &Harness, json: &[u8], options: &[&str]) -> CallResult {
    call(
        harness,
        "decode",
        &[
            Term::Binary(json.to_vec()),
            list(options.iter().map(|name| atom(name)).collect()),
        ],
    )
}

fn atom(name: &str) -> Term {
    Term::Atom(Atom::from_utf8(name.as_bytes()).expect("atom"))
}

fn list(elements: Vec<Term>) -> Term {
    if elements.is_empty() {
        return Term::Nil;
    }
    Term::List {
        elements,
        tail: Box::new(Term::Nil),
    }
}

fn binary(text: &str) -> Term {
    Term::Binary(text.as_bytes().to_vec())
}

fn float(value: f64) -> Term {
    Term::Float(EtfFloat::try_from(value).expect("finite float"))
}

fn object(members: Vec<(Term, Term)>) -> Term {
    Term::Tuple(vec![list(
        members
            .into_iter()
            .map(|(key, value)| Term::Tuple(vec![key, value]))
            .collect(),
    )])
}

fn error_reason(result: CallResult) -> Term {
    let (class, _, reason, _) = result.expect_exception().into_parts();
    assert_eq!(class, dreamvm_error::Class::Error);
    dreamvm_etf::owned_to_etf(reason).expect("project reason")
}

fn fault(position: u8, kind: &str) -> Term {
    Term::Tuple(vec![Term::SmallInteger(position), atom(kind)])
}

#[test]
fn decode_builds_every_value_kind() {
    let harness = harness();
    let document =
        br#"{"s":"caf\u00e9 \ud83d\ude00","n":[1,-2,300,1.5,1e2,true,false,null],"o":{}}"#;
    decode(&harness, document, &[]).expect_value(object(vec![
        (binary("s"), binary("caf\u{e9} \u{1f600}")),
        (
            binary("n"),
            list(vec![
                Term::SmallInteger(1),
                Term::Integer(-2),
                Term::Integer(300),
                float(1.5),
                float(100.0),
                atom("true"),
                atom("false"),
                atom("null"),
            ]),
        ),
        (binary("o"), object(vec![])),
    ]));
}

#[test]
fn decode_keeps_integers_beyond_64_bits_exact() {
    let harness = harness();
    let value: u128 = 123_456_789_012_345_678_901_234_567_890;
    let mut digits = value.to_le_bytes().to_vec();
    while digits.last() == Some(&0) {
        digits.pop();
    }
    let big = BigInt {
        sign: Sign::Positive,
        digits,
    };
    decode(&harness, b"[123456789012345678901234567890]", &[])
        .expect_value(list(vec![Term::BigInt(big)]));
}

#[test]
fn use_nil_decodes_null_as_the_atom_nil() {
    let harness = harness();
    decode(&harness, b"[null]", &["use_nil"]).expect_value(list(vec![atom("nil")]));
}

#[test]
fn return_trailer_wraps_the_value_and_the_unread_bytes() {
    let harness = harness();
    decode(&harness, b"1 2", &["return_trailer"]).expect_value(Term::Tuple(vec![
        atom("has_trailer"),
        Term::SmallInteger(1),
        binary("2"),
    ]));
    decode(&harness, b"[1] ", &["return_trailer"]).expect_value(list(vec![Term::SmallInteger(1)]));
}

#[test]
fn dedupe_keys_keeps_the_last_occurrence_of_a_repeated_name() {
    let harness = harness();
    let json = br#"{"a":1,"b":2,"a":3}"#;
    decode(&harness, json, &[]).expect_value(object(vec![
        (binary("a"), Term::SmallInteger(1)),
        (binary("b"), Term::SmallInteger(2)),
        (binary("a"), Term::SmallInteger(3)),
    ]));
    decode(&harness, json, &["dedupe_keys"]).expect_value(object(vec![
        (binary("b"), Term::SmallInteger(2)),
        (binary("a"), Term::SmallInteger(3)),
    ]));
    decode(&harness, json, &["return_maps"]).expect_value(Term::Map(vec![
        (binary("a"), Term::SmallInteger(3)),
        (binary("b"), Term::SmallInteger(2)),
    ]));
}

#[test]
fn malformed_documents_raise_jiffys_position_and_kind() {
    let harness = harness();
    for (json, position, kind) in [
        (&b"[1, tru]"[..], 5, "invalid_literal"),
        (b"[1e400, ]", 9, "invalid_json"),
        (b"[1]x", 4, "invalid_trailing_data"),
        (b"[1,2", 5, "truncated_json"),
        (b"[01]", 2, "invalid_number"),
        (b"\"a\\x\"", 4, "invalid_string"),
    ] {
        assert_eq!(
            error_reason(decode(&harness, json, &[])),
            fault(position, kind),
            "{}",
            String::from_utf8_lossy(json)
        );
    }
}

#[test]
fn a_number_beyond_a_finite_double_raises_range_after_a_valid_parse() {
    let harness = harness();
    assert_eq!(
        error_reason(decode(&harness, b"[1, 1e400]", &[])),
        Term::Tuple(vec![atom("range"), binary("1e400")])
    );
}

#[test]
fn nesting_depth_is_not_capped() {
    let harness = harness();
    let depth = 3000;
    let mut json = vec![b'['; depth];
    json.extend(std::iter::repeat_n(b']', depth));
    let mut expected = Term::Nil;
    for _ in 1..depth {
        expected = list(vec![expected]);
    }
    decode(&harness, &json, &[]).expect_value(expected);
}

#[test]
fn encode_writes_floats_in_jiffys_shortest_layout() {
    let harness = harness();
    for (value, text) in [
        (1.0, "1.0"),
        (100.0, "100.0"),
        (-0.0, "0.0"),
        (1.0e300, "1.0e300"),
        (1.5, "1.5"),
        (1.0e-5, "1.0e-5"),
        (123456789.0, "123456789.0"),
    ] {
        call(&harness, "encode", &[float(value)]).expect_value(binary(text));
    }
}

fn range(text: &str) -> Term {
    Term::Tuple(vec![atom("range"), binary(text)])
}

/// jiffy raises `{range, Text}` from the finished tree, so a number in a
/// member that deduplication drops never raises.
#[test]
fn a_dropped_out_of_range_member_does_not_raise() {
    let harness = harness();
    let json = br#"{"a":1e400,"a":1}"#;
    decode(&harness, json, &["return_maps"])
        .expect_value(Term::Map(vec![(binary("a"), Term::SmallInteger(1))]));
    decode(&harness, json, &["dedupe_keys"])
        .expect_value(object(vec![(binary("a"), Term::SmallInteger(1))]));
    assert_eq!(
        error_reason(decode(&harness, json, &[])),
        range("1e400"),
        "a proplist keeps both members"
    );
}

/// With `return_maps` jiffy visits members in map order, so the smallest
/// key's out-of-range number is reported, not the first in the document.
#[test]
fn return_maps_reports_the_first_out_of_range_member_in_key_order() {
    let harness = harness();
    let json = br#"{"b":1e400,"a":2e400}"#;
    assert_eq!(
        error_reason(decode(&harness, json, &["return_maps"])),
        range("2e400")
    );
    assert_eq!(error_reason(decode(&harness, json, &[])), range("1e400"));
    assert_eq!(
        error_reason(decode(
            &harness,
            br#"[{"x":[3e400]},{"y":4e400}]"#,
            &["return_maps"]
        )),
        range("3e400")
    );
}

/// A value that rounds to zero is flagged out of range by the NIF, and
/// jiffy's Erlang wrapper recomputes it as `IVal * math:pow(10, EVal)`.
#[test]
fn an_underflowing_number_follows_the_wrappers_arithmetic() {
    let harness = harness();
    decode(&harness, b"[0.00000024703282e-317, 1e-400]", &[])
        .expect_value(list(vec![float(5.0e-324), float(0.0)]));
}

fn decode_with(harness: &Harness, data: Term, options: Term) -> CallResult {
    call(harness, "decode", &[data, options])
}

fn tuple_option(name: &str, value: Term) -> Term {
    Term::Tuple(vec![atom(name), value])
}

fn one() -> Term {
    list(vec![Term::SmallInteger(1)])
}

#[test]
fn byte_count_options_accept_zero_and_reject_what_is_not_a_uint32() {
    let harness = harness();
    let json = || Term::Binary(b"[1]".to_vec());
    for name in ["bytes_per_red", "bytes_per_iter"] {
        for count in [Term::SmallInteger(0), Term::Integer(i32::MAX)] {
            decode_with(&harness, json(), list(vec![tuple_option(name, count)]))
                .expect_value(one());
        }
        for bad in [Term::Integer(-1), atom("x")] {
            assert_eq!(
                error_reason(decode_with(
                    &harness,
                    json(),
                    list(vec![tuple_option(name, bad)])
                )),
                atom("badarg"),
                "{name}"
            );
        }
    }
    call(
        &harness,
        "encode",
        &[
            one(),
            list(vec![tuple_option("bytes_per_red", Term::SmallInteger(0))]),
        ],
    )
    .expect_value(binary("[1]"));
}

#[test]
fn null_term_must_be_an_atom() {
    let harness = harness();
    let null = || Term::Binary(b"[null]".to_vec());
    assert_eq!(
        error_reason(decode_with(
            &harness,
            null(),
            list(vec![tuple_option("null_term", Term::SmallInteger(5))])
        )),
        atom("badarg")
    );
    decode_with(
        &harness,
        null(),
        list(vec![tuple_option("null_term", atom("foo"))]),
    )
    .expect_value(list(vec![atom("foo")]));
}

/// `jiffy:decode/2` only checks `is_list(Options)`; the NIF stops reading at an
/// improper tail. Anything else matches no clause of the wrapper.
#[test]
fn decode_option_list_shapes_follow_the_wrapper() {
    let harness = harness();
    let json = || Term::Binary(b"[1]".to_vec());
    decode_with(
        &harness,
        json(),
        Term::List {
            elements: vec![atom("return_maps")],
            tail: Box::new(atom("foo")),
        },
    )
    .expect_value(one());
    for options in [
        atom("foo"),
        Term::SmallInteger(3),
        Term::Tuple(vec![atom("a")]),
    ] {
        assert_eq!(
            error_reason(decode_with(&harness, json(), options)),
            atom("function_clause")
        );
    }
}

/// `iolist_to_binary/1` runs first for a list, so bad list content is a
/// `badarg`; data that is neither binary nor list has no wrapper clause.
#[test]
fn decode_data_shapes_follow_the_wrapper() {
    let harness = harness();
    for data in [
        Term::List {
            elements: vec![Term::Binary(b"1".to_vec())],
            tail: Box::new(atom("foo")),
        },
        list(vec![Term::Integer(256)]),
        list(vec![Term::Integer(-1)]),
        list(vec![list(vec![Term::Binary(b"1".to_vec())]), atom("foo")]),
    ] {
        assert_eq!(
            error_reason(decode_with(&harness, data, Term::Nil)),
            atom("badarg")
        );
    }
    for data in [atom("foo"), Term::SmallInteger(5)] {
        assert_eq!(
            error_reason(decode_with(&harness, data, Term::Nil)),
            atom("function_clause")
        );
    }
    decode_with(
        &harness,
        list(vec![
            Term::Binary(b"[1,".to_vec()),
            list(vec![Term::SmallInteger(b'2'), Term::Binary(b"]".to_vec())]),
        ]),
        Term::Nil,
    )
    .expect_value(list(vec![Term::SmallInteger(1), Term::SmallInteger(2)]));
}
