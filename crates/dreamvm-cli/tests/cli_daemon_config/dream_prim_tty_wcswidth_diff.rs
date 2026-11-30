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
// The padding probes have no tparm parameters, so they isolate tputs' `$<...>`
// grammar from capability expansion. The parameter probes cover the C `long`
// domain that ncurses narrows to `int`.
const TERMCAP_DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    io:format("tinfo|~kw~n", [prim_tty:tinfo()]),
    [io:format("padding|~w~n", [prim_tty:tputs(Cap, [])])
     || Cap <- [<<"a$<5>b">>, <<"a$<5x>b">>, <<"a$<.>b">>, <<"a$<5.55*/>b">>,
                <<"a$<*>b">>, <<"a$<5>">>, <<"a$x$">>, <<"a$<5>>b">>, <<"a$<5x">>,
                <<"a$$<5>b">>, <<"a$<abc>b>">>, <<"a$<5yz>b">>]],
    [io:format("param|~w~n", [tputs(<<"%p1%d">>, Params)])
     || Params <- [[5], [4294967301], [2147483648], [-2147483649],
                   [9223372036854775807], [-9223372036854775808],
                   [9223372036854775808], [1.0], [1|2], foo]],
    io:format("nine|~w~n", [tputs(<<"%p1%d%p9%d">>, lists:seq(1, 9))]),
    halt(0).

tputs(Cap, Params) ->
    try prim_tty:tputs(Cap, Params) catch error:Reason -> {error, Reason} end.
"#;

#[test]
fn prim_tty_termcap_inventory_and_tputs_match_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = support::executable_tempfile("prim-tty-termcap", ".escript", TERMCAP_DRIVER);
    let otp = run_otp_escript(&otp_root, &script, &[]);
    let dream = run_dream_escript(&otp_root, &script, &[]);
    let expected = result_lines(&otp);
    assert!(
        expected
            .first()
            .is_some_and(|l| l.starts_with("tinfo|#{bool => [#{")),
        "OTP capability inventory changed: {otp}"
    );
    assert_eq!(
        expected[1..],
        [
            "padding|{ok,<<97,98>>}",
            "padding|{ok,<<97,62,98>>}",
            "padding|{ok,<<97,98>>}",
            "padding|{ok,<<97,98>>}",
            "padding|{ok,<<97,36,60,42,62,98>>}",
            "padding|{ok,<<97>>}",
            "padding|{ok,<<97,36,120,36>>}",
            "padding|{ok,<<97,62,98>>}",
            "padding|{ok,<<97,36,60,53,120>>}",
            "padding|{ok,<<97,36,36,60,53,62,98>>}",
            "padding|{ok,<<97,36,60,97,98,99,62,98,62>>}",
            "padding|{ok,<<97,122,62,98>>}",
            "param|{ok,<<53>>}",
            "param|{ok,<<53>>}",
            "param|{ok,<<45,50,49,52,55,52,56,51,54,52,56>>}",
            "param|{ok,<<50,49,52,55,52,56,51,54,52,55>>}",
            "param|{ok,<<45,49>>}",
            "param|{ok,<<48>>}",
            "param|{error,badarg}",
            "param|{error,badarg}",
            "param|{error,badarg}",
            "param|{error,badarg}",
            "nine|{ok,<<49,57>>}",
        ],
        "OTP tputs oracle changed: {otp}"
    );
    let actual = result_lines(&dream);
    assert_result_lines_match(
        &actual,
        &expected,
        &dream,
        "prim_tty termcap inventory/tputs",
    );
}

// OTP's NIF writes a tenth parameter past its nine-slot array and aborts the
// emulator, so this limit has no oracle: DREAM refuses the list instead.
const TPUTS_PARAM_LIMIT_DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    R = try prim_tty:tputs(<<"%p1%d">>, lists:seq(1, 10)) catch error:Reason -> {error, Reason} end,
    io:format("ten|~w~n", [R]),
    halt(0).
"#;

#[test]
fn prim_tty_tputs_refuses_more_than_nine_parameters() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = support::executable_tempfile("prim-tty-ten", ".escript", TPUTS_PARAM_LIMIT_DRIVER);
    let dream = run_dream_escript(&otp_root, &script, &[]);
    assert_eq!(result_lines(&dream), ["ten|{error,badarg}"], "{dream}");
}
