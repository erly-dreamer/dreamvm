//! Unknown HTTP header fields through the real selected BIF provider.
//!
//! Expected output captured from OTP 29.0.5: transformed field names are
//! title-cased, while the original name, value, and residual input stay exact.

use dreamvm_test_harness::{Harness, parse_term_notation};
use erly_etf::Term;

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
