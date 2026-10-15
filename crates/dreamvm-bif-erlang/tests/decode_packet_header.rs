//! Unknown HTTP header fields through the real selected BIF provider.
//!
//! Expected output captured from OTP 29.0.5: transformed field names are
//! title-cased, while the original name, value, and residual input stay exact.

use dreamvm_test_harness::{Harness, parse_term_notation};
use erly_etf::Term;

#[test]
fn unknown_header_keeps_transformed_and_original_fields_in_both_modes() {
    for (mode, fields) in [
        ("httph", r#""X-Mixed-Header","x-miXeD-HeAdEr","v=1""#),
        (
            "httph_bin",
            r#"<<"X-Mixed-Header">>,<<"x-miXeD-HeAdEr">>,<<"v=1">>"#,
        ),
    ] {
        let mut harness = Harness::new();
        harness.load_fixture("fun_call_test").expect("apply wrapper");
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
        let expected = format!(r#"{{ok,{{http_header,0,{fields}}},<<"next">>}}"#);
        result.expect_value(parse_term_notation(&expected).expect("OTP result"));
    }
}
