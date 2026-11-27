//! Differential testing for ETF bignum header cutoff and legacy float parsing against OTP.

#[allow(unused_imports)]
use crate::support;

use support::{
    assert_result_lines_match, otp_root, result_lines, run_dream_escript, run_otp_escript,
};

const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    % F-0001: bignum tag and external_size
    V1984 = 1 bsl 1984,
    Bin1984 = term_to_binary(V1984),
    <<131, Tag1984, Size1984, _/binary>> = Bin1984,
    io:format("bignum_1984|~p|~p|~p~n", [Tag1984, Size1984, erlang:external_size(V1984)]),

    V2040Minus1 = (1 bsl 2040) - 1,
    Bin2040Minus1 = term_to_binary(V2040Minus1),
    <<131, Tag2040Minus1, Size2040Minus1, _/binary>> = Bin2040Minus1,
    io:format("bignum_2040_minus_1|~p|~p|~p~n", [Tag2040Minus1, Size2040Minus1, erlang:external_size(V2040Minus1)]),

    V2040 = 1 bsl 2040,
    Bin2040 = term_to_binary(V2040),
    <<131, Tag2040, Size2040:32, _/binary>> = Bin2040,
    io:format("bignum_2040|~p|~p|~p~n", [Tag2040, Size2040, erlang:external_size(V2040)]),

    % F-0002: FLOAT_EXT parsing
    TryDecode = fun(Payload) ->
        Frame = <<131, 99, Payload/binary>>,
        try binary_to_term(Frame) of
            V -> {value, V}
        catch
            error:badarg -> badarg
        end
    end,
    Pad = fun(Str) ->
        Bytes = list_to_binary(Str),
        Len = byte_size(Bytes),
        <<Bytes/binary, 0:(31 - Len)/unit:8>>
    end,
    io:format("float_normal|~p~n", [TryDecode(Pad("3.14"))]),
    io:format("float_comma|~p~n", [TryDecode(Pad("3,14"))]),
    io:format("float_lead_ws|~p~n", [TryDecode(Pad("  3.14"))]),
    io:format("float_trail_ws|~p~n", [TryDecode(Pad("3.14  "))]),
    io:format("float_radixless|~p~n", [TryDecode(Pad("3e5"))]),
    io:format("float_traildot|~p~n", [TryDecode(Pad("3."))]),
    io:format("float_overflow|~p~n", [TryDecode(Pad("1.0e400"))]),
    io:format("float_no_nul|~p~n", [TryDecode(binary:copy(<<"1">>, 31))]),
    ok.
"#;

#[test]
fn etf_parity_diff_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = support::executable_tempfile("etf-parity-diff", ".escript", PROBE);
    let otp_out = run_otp_escript(&otp_root, &script, &[]);
    let dream_out = run_dream_escript(&otp_root, &script, &[]);
    let otp = result_lines(&otp_out);
    let dream = result_lines(&dream_out);

    assert_result_lines_match(
        &dream,
        &otp,
        &dream_out,
        "DREAM ETF parity diverged from pinned OTP",
    );
}

#[test]
fn native_name_encoding_unset_locale_matches_otp() {
    use std::process::Command;
    use support::{dream_bin, tool_bin};

    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = support::executable_tempfile(
        "native-name-enc-diff",
        ".escript",
        "#!/usr/bin/env escript\n%%! -noshell\nmain(_) -> io:format(\"enc|~p~n\", [file:native_name_encoding()]).\n",
    );
    let otp_raw = Command::new(tool_bin(&otp_root, "escript"))
        .arg(&*script)
        .env_remove("LC_ALL")
        .env_remove("LC_CTYPE")
        .env_remove("LANG")
        .output()
        .expect("spawn OTP escript");
    let dream_raw = Command::new(dream_bin())
        .arg("escript")
        .arg(&*script)
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off")
        .env_remove("LC_ALL")
        .env_remove("LC_CTYPE")
        .env_remove("LANG")
        .output()
        .expect("spawn dreamvm escript");
    let otp_out = format!(
        "{}{}",
        String::from_utf8_lossy(&otp_raw.stdout),
        String::from_utf8_lossy(&otp_raw.stderr)
    );
    let dream_out = format!(
        "{}{}",
        String::from_utf8_lossy(&dream_raw.stdout),
        String::from_utf8_lossy(&dream_raw.stderr)
    );
    let otp = result_lines(&otp_out);
    let dream = result_lines(&dream_out);
    assert_result_lines_match(
        &dream,
        &otp,
        &dream_out,
        "DREAM file:native_name_encoding/0 with unset locale diverged from pinned OTP",
    );
}
