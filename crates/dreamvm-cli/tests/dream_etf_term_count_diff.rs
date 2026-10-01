//! Real BEAM differential for a valid ETF graph beyond the former node cap.

mod support;

use support::{
    assert_result_lines_match, otp_root, result_lines, run_dream_escript, run_otp_escript,
};

const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Count = 65537,
    %% LIST_EXT followed by Count SMALL_INTEGER_EXT values and NIL_EXT.
    Binary = <<131, 108, 0, 1, 0, 1,
               (binary:copy(<<97, 1>>, Count))/binary, 106>>,
    Decoded = binary_to_term(Binary),
    io:format("plain|~p~n", [length(Decoded) =:= Count]),
    {UsedDecoded, Used} = binary_to_term(Binary, [used]),
    io:format("used|~p~n", [length(UsedDecoded) =:= Count andalso
                               Used =:= byte_size(Binary)]),
    ok.
"#;

#[test]
fn etf_term_count_follows_the_byte_envelope() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = support::executable_tempfile("etf-term-count", ".escript", PROBE);
    let otp_out = run_otp_escript(&otp_root, &script, &[]);
    let dream_out = run_dream_escript(&otp_root, &script, &[]);
    let otp = result_lines(&otp_out);
    let dream = result_lines(&dream_out);

    assert_eq!(
        otp,
        vec!["plain|true", "used|true"],
        "pinned OTP: {otp_out}"
    );
    assert_result_lines_match(&dream, &otp, &dream_out, "ETF node count diverged from OTP");
}
