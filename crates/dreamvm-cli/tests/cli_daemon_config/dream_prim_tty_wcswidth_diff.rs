//! Pinned OTP differential for the native-wchar iolist NIF.

#[allow(unused_imports)]
use crate::support;

use support::{
    assert_result_lines_match, otp_root, result_lines, run_dream_escript, run_otp_escript,
};

const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    probe(empty, []),
    probe(ascii, [65,0,0,0]),
    probe(nested, [[65,0], <<0,0>>, <<66,0,0,0>>]),
    probe(short, [65,0,0]),
    probe(trailing, [65,0,0,0,255]),
    probe(control, [1,0,0,0]),
    probe(improper, [65,0,0|<<0>>]),
    probe(nul_later, [65,0,0,0,0,0,0,0,1,0,0,0]),
    probe(bad_byte, [256]),
    probe(bad_after_nul, [0,0,0,0,256]),
    probe(long, binary:copy(<<65,0,0,0>>, 9000)),
    halt(0).

probe(Label, Input) ->
    Result = try prim_tty:wcswidth(Input) of
        Value -> {return, Value}
    catch
        Class:Reason -> {exception, Class, Reason}
    end,
    io:format("~p|~p~n", [Label, Result]).
"#;

#[test]
fn prim_tty_wcswidth_matches_pinned_native_wchar_iolist() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = support::executable_tempfile("prim-tty-wcswidth", ".escript", DRIVER);
    let otp = run_otp_escript(&otp_root, &script, &[]);
    let dream = run_dream_escript(&otp_root, &script, &[]);
    let expected = result_lines(&otp);
    assert_eq!(
        expected,
        [
            "empty|{return,{ok,0}}",
            "ascii|{return,{ok,1}}",
            "nested|{return,{ok,2}}",
            "short|{return,{ok,0}}",
            "trailing|{return,{ok,1}}",
            "control|{return,{error,not_printable}}",
            "improper|{return,{ok,1}}",
            "nul_later|{return,{ok,1}}",
            "bad_byte|{exception,error,badarg}",
            "bad_after_nul|{exception,error,badarg}",
            "long|{return,{ok,9000}}",
        ],
        "OTP prim_tty:wcswidth oracle changed: {otp}"
    );
    let actual = result_lines(&dream);
    assert_result_lines_match(&actual, &expected, &dream, "prim_tty:wcswidth/1");
}

// `~kw` emits the complete ncurses inventory with deterministic map-key
// order and no pretty-printer wrapping. Comparing every row checks the C NIF's
// forward-scan/prepend list order and each name/code/full_name charlist.
// The padding probe has no tparm parameters, so it isolates tputs' `$<...>`
// processing from capability expansion.
const TERMCAP_DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    io:format("tinfo|~kw~n", [prim_tty:tinfo()]),
    io:format("padding|~w~n", [prim_tty:tputs(<<"a$<5>b">>, [])]),
    halt(0).
"#;

#[test]
fn prim_tty_termcap_inventory_and_padding_match_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = support::executable_tempfile("prim-tty-termcap", ".escript", TERMCAP_DRIVER);
    let otp = run_otp_escript(&otp_root, &script, &[]);
    let dream = run_dream_escript(&otp_root, &script, &[]);
    let expected = result_lines(&otp);
    assert_eq!(expected.len(), 2, "OTP termcap oracle changed: {otp}");
    assert!(
        expected[0].starts_with("tinfo|#{bool => [#{"),
        "OTP capability inventory changed: {otp}"
    );
    assert_eq!(
        expected[1], "padding|{ok,<<97,98>>}",
        "OTP tputs padding oracle changed: {otp}"
    );
    let actual = result_lines(&dream);
    assert_result_lines_match(
        &actual,
        &expected,
        &dream,
        "prim_tty termcap inventory/padding",
    );
}
