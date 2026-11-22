//! Real BEAM differentials for valid ETF beyond former default policy caps.

#[allow(unused_imports)]
use crate::support;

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

const SIZE_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Owner = self(),
    put(etf_owner, Owner),
    self() ! etf_unread,
    Size = 32 * 1024 * 1024 + 1,
    Payload = binary:copy(<<90>>, Size),
    Body = <<109, Size:32, Payload/binary>>,
    Plain = <<131, Body/binary>>,
    Compressed = <<131, 80, (byte_size(Body)):32,
                   (zlib:compress(Body))/binary>>,
    io:format("plain_size|~p~n", [check(Plain, Payload)]),
    io:format("compressed_size|~p~n", [check(Compressed, Payload)]),
    true = erlang:garbage_collect(),
    Owner = get(etf_owner),
    Owner = self(),
    receive etf_unread -> ok after 0 -> error(lost_unread) end,
    io:format("caller_reuse|true~n").
check(Encoded, Payload) ->
    try
        Payload = binary_to_term(Encoded),
        {Payload, Used} = binary_to_term(<<Encoded/binary, 0, 1>>, [safe, used]),
        byte_size(Encoded) =:= Used
    catch error:Reason -> {error, Reason}
    end.
"#;

#[test]
fn etf_decode_has_no_unrequested_size_ceiling() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = support::executable_tempfile("etf-size", ".escript", SIZE_PROBE);
    let otp_out = run_otp_escript(&otp_root, &script, &[]);
    let dream_out = run_dream_escript(&otp_root, &script, &[]);
    let otp = result_lines(&otp_out);
    let dream = result_lines(&dream_out);
    assert_eq!(
        otp,
        vec![
            "plain_size|true",
            "compressed_size|true",
            "caller_reuse|true"
        ],
        "pinned OTP: {otp_out}"
    );
    assert_result_lines_match(&dream, &otp, &dream_out, "ETF size diverged from OTP");
}
