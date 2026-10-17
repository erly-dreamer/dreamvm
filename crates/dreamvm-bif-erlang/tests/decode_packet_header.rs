//! Unknown HTTP header fields through the real selected BIF provider.
//!
//! Expected output captured from OTP 29.0.5: transformed field names are
//! title-cased, while the original name, value, and residual input stay exact.

use dreamvm_test_harness::{Harness, parse_term_notation};
use erly_etf::{BitBinary, Term};

fn call_decode_packet(
    harness: &Harness,
    packet_type: Term,
    subject: Term,
    options: Term,
) -> dreamvm_test_harness::CallResult {
    harness.call(
        "fun_call_test",
        "apply_local",
        &[
            Term::Export(erly_etf::Export {
                module: "erlang".parse().expect("module"),
                function: "decode_packet".parse().expect("function"),
                arity: 3,
            }),
            Term::List {
                elements: vec![packet_type, subject, options],
                tail: Box::new(Term::Nil),
            },
        ],
    )
}

#[test]
fn unknown_header_keeps_transformed_and_original_fields_in_both_modes() {
    for mode in ["httph", "httph_bin"] {
        let mut harness = Harness::new();
        harness
            .load_fixture("fun_call_test")
            .expect("apply wrapper");
        let arguments = Term::List {
            elements: vec![
                parse_term_notation(mode).expect("packet mode"),
                Term::Binary(b"x-miXeD-HeAdEr: v=1\r\nnext".to_vec()),
                Term::Nil,
            ],
            tail: Box::new(Term::Nil),
        };
        let result = harness.call(
            "fun_call_test",
            "apply_local",
            &[
                Term::Export(erly_etf::Export {
                    module: "erlang".parse().expect("module"),
                    function: "decode_packet".parse().expect("function"),
                    arity: 3,
                }),
                arguments,
            ],
        );
        let field = |bytes: &[u8]| {
            if mode == "httph_bin" {
                Term::Binary(bytes.to_vec())
            } else {
                Term::List {
                    elements: bytes.iter().copied().map(Term::SmallInteger).collect(),
                    tail: Box::new(Term::Nil),
                }
            }
        };
        result.expect_value(Term::Tuple(vec![
            parse_term_notation("ok").expect("result atom"),
            Term::Tuple(vec![
                parse_term_notation("http_header").expect("header atom"),
                Term::SmallInteger(0),
                field(b"X-Mixed-Header"),
                field(b"x-miXeD-HeAdEr"),
                field(b"v=1"),
            ]),
            Term::Binary(b"next".to_vec()),
        ]));
    }
}

#[test]
fn raw_sized_pending_and_rejected_packets_keep_their_direct_bif_results() {
    let mut harness = Harness::new();
    harness
        .load_fixture("fun_call_test")
        .expect("apply wrapper");

    let atom = |name: &str| parse_term_notation(name).expect("atom");
    call_decode_packet(
        &harness,
        atom("raw"),
        Term::Binary(b"packet and residual".to_vec()),
        Term::Nil,
    )
    .expect_value(Term::Tuple(vec![
        atom("ok"),
        Term::Binary(b"packet and residual".to_vec()),
        Term::Binary(Vec::new()),
    ]));

    call_decode_packet(
        &harness,
        Term::SmallInteger(4),
        Term::Binary(b"\0\0\0\x02xyTAIL".to_vec()),
        Term::Nil,
    )
    .expect_value(Term::Tuple(vec![
        atom("ok"),
        Term::Binary(b"xy".to_vec()),
        Term::Binary(b"TAIL".to_vec()),
    ]));

    call_decode_packet(
        &harness,
        Term::SmallInteger(1),
        Term::Binary(b"\x03x".to_vec()),
        Term::Nil,
    )
    .expect_value(Term::Tuple(vec![atom("more"), Term::SmallInteger(4)]));

    let packet_size = atom("packet_size");
    let options = Term::List {
        elements: vec![Term::Tuple(vec![packet_size, Term::SmallInteger(1)])],
        tail: Box::new(Term::Nil),
    };
    call_decode_packet(
        &harness,
        Term::SmallInteger(1),
        Term::Binary(b"\x03abc".to_vec()),
        options,
    )
    .expect_value(Term::Tuple(vec![atom("error"), atom("invalid")]));

    let partial = Term::BitBinary(
        BitBinary::new(vec![0b1010_0000], 3).expect("valid partial byte"),
    );
    let (class, _, reason, _) = call_decode_packet(&harness, atom("raw"), partial, Term::Nil)
        .expect_exception()
        .into_parts();
    assert_eq!(class, dreamvm_error::Class::Error);
    let reason = dreamvm_etf::owned_to_etf(reason).expect("project badarg reason");
    assert!(matches!(reason, Term::Atom(atom) if atom.as_str() == "badarg"));
}
