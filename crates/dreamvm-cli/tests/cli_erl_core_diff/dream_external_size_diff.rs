//! Selected external_size/1,2 against the pinned OTP emulator.
//! Compression is parsed but the measured ETF form stays uncompressed.

#[allow(unused_imports)]
use crate::support;

use support::{otp_root, run_dream_escript, run_otp_escript, tempdir};

const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Pr = fun(Tag, Value) -> io:format("~s=~0tp~n", [Tag, Value]) end,
    Bad = fun(Opts) ->
        try erlang:external_size(<<1>>, Opts)
        catch error:badarg -> badarg
        end
    end,
    T = {ok, lists:duplicate(1000, 17), <<1:3>>},
    Pr("plain", {erlang:external_size(T), byte_size(term_to_binary(T))}),
    Pr("compression", {erlang:external_size(T, [compressed]),
                       erlang:external_size(T, [{compressed, 9}]),
                       erlang:external_size(T, [{compressed, 0}])}),
    Pr("versions", {erlang:external_size(1.5, [{minor_version, 0}]),
                    erlang:external_size(1.5, [{minor_version, 2}])}),
    Ref = make_ref(),
    Pr("local", {erlang:external_size(Ref, [local]),
                 erlang:external_size(Ref, [local, compressed])}),
    Pr("bad", {Bad([bogus]), Bad([{compressed, 10}]),
               Bad([compressed | bad])}).
"#;

const EXPECTED: [&str; 5] = [
    "plain={1017,1017}",
    "compression={1017,1017,1017}",
    "versions={33,10}",
    "local={26,26}",
    "bad={badarg,badarg,badarg}",
];

fn result_lines(output: &str) -> Vec<&str> {
    output.lines().filter(|line| line.contains('=')).collect()
}

#[test]
fn external_size_matches_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("external-size");
    let script = dir.join("probe.escript");
    std::fs::write(&script, PROBE).expect("write external-size BEAM probe");

    let otp = run_otp_escript(&otp_root, &script, &[]);
    let dream = run_dream_escript(&otp_root, &script, &[]);
    assert_eq!(result_lines(&otp).as_slice(), EXPECTED.as_slice());
    assert_eq!(result_lines(&dream), result_lines(&otp));
}
