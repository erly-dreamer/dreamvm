//! Direct resource creation, size, and empty-buffer skip against pinned OTP.

mod support;

use support::{
    assert_result_lines_match, otp_root, result_lines, run_dream_escript, run_otp_escript,
};

const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Buffer = prim_buffer:new(),
    io:format("new|~p~n", [is_reference(Buffer)]),
    io:format("empty_size|~p~n", [prim_buffer:size(Buffer)]),
    io:format("wrong_atom|~p~n", [guard(fun() -> prim_buffer:size(nope) end)]),
    io:format("wrong_ref|~p~n", [guard(fun() -> prim_buffer:size(make_ref()) end)]),
    io:format("skip_zero|~p~n", [guard(fun() -> prim_buffer:skip(Buffer, 0) end)]),
    io:format("size_after_skip|~p~n", [prim_buffer:size(Buffer)]),
    io:format("skip_excess|~p~n", [guard(fun() -> prim_buffer:skip(Buffer, 1) end)]),
    io:format("skip_negative|~p~n", [guard(fun() -> prim_buffer:skip(Buffer, -1) end)]),
    io:format("skip_overflow|~p~n", [guard(fun() -> prim_buffer:skip(Buffer, 18446744073709551616) end)]),
    io:format("skip_wrong_ref|~p~n", [guard(fun() -> prim_buffer:skip(make_ref(), 0) end)]),
    halt(0).

guard(Fun) ->
    try Fun() of
        Value -> {return, Value}
    catch
        Class:Reason -> {exception, Class, Reason}
    end.
"#;

#[test]
fn prim_buffer_new_size_skip_and_wrong_resource_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = support::executable_tempfile("prim-buffer-new-size", ".escript", DRIVER);
    let otp = run_otp_escript(&otp_root, &script, &[]);
    let dream = run_dream_escript(&otp_root, &script, &[]);
    let expected = result_lines(&otp);
    assert_eq!(
        expected,
        [
            "new|true",
            "empty_size|0",
            "wrong_atom|{exception,error,badarg}",
            "wrong_ref|{exception,error,badarg}",
            "skip_zero|{return,ok}",
            "size_after_skip|0",
            "skip_excess|{exception,error,badarg}",
            "skip_negative|{exception,error,badarg}",
            "skip_overflow|{exception,error,badarg}",
            "skip_wrong_ref|{exception,error,badarg}",
        ],
        "OTP prim_buffer oracle changed: {otp}"
    );
    let actual = result_lines(&dream);
    assert_result_lines_match(&actual, &expected, &dream, "prim_buffer new/size/skip");
}
