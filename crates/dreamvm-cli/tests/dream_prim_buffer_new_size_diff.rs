//! Direct buffer creation, size, skip, iovec write, and read against pinned OTP.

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
    Written = prim_buffer:new(),
    io:format("write_flat|~p~n", [guard(fun() -> prim_buffer:write(Written, [<<"ab">>, <<>>, <<"cd">>]) end)]),
    io:format("written_size|~p~n", [prim_buffer:size(Written)]),
    io:format("skip_written|~p~n", [guard(fun() -> prim_buffer:skip(Written, 2) end)]),
    io:format("remaining_size|~p~n", [prim_buffer:size(Written)]),
    io:format("read_one|~p~n", [guard(fun() -> prim_buffer:read(Written, 1) end)]),
    io:format("read_zero|~p~n", [guard(fun() -> prim_buffer:read(Written, 0) end)]),
    io:format("read_excess|~p~n", [guard(fun() -> prim_buffer:read(Written, 2) end)]),
    io:format("read_negative|~p~n", [guard(fun() -> prim_buffer:read(Written, -1) end)]),
    io:format("read_wrong_ref|~p~n", [guard(fun() -> prim_buffer:read(make_ref(), 0) end)]),
    io:format("after_read_size|~p~n", [prim_buffer:size(Written)]),
    io:format("write_bare_binary|~p~n", [guard(fun() -> prim_buffer:write(Written, <<"x">>) end)]),
    io:format("write_byte|~p~n", [guard(fun() -> prim_buffer:write(Written, [120]) end)]),
    io:format("write_nested|~p~n", [guard(fun() -> prim_buffer:write(Written, [[<<"x">>]]) end)]),
    io:format("write_improper|~p~n", [guard(fun() -> prim_buffer:write(Written, [<<"x">>|bad]) end)]),
    io:format("after_invalid_size|~p~n", [prim_buffer:size(Written)]),
    Partial = prim_buffer:new(),
    io:format("write_late_badarg|~p~n", [guard(fun() -> prim_buffer:write(Partial, lists:duplicate(80, <<1>>) ++ [bad]) end)]),
    io:format("partial_size|~p~n", [prim_buffer:size(Partial)]),
    halt(0).

guard(Fun) ->
    try Fun() of
        Value -> {return, Value}
    catch
        Class:Reason -> {exception, Class, Reason}
    end.
"#;

#[test]
fn prim_buffer_new_size_skip_write_read_and_wrong_resource_match_otp() {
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
            "write_flat|{return,ok}",
            "written_size|4",
            "skip_written|{return,ok}",
            "remaining_size|2",
            "read_one|{return,<<\"c\">>}",
            "read_zero|{return,<<>>}",
            "read_excess|{exception,error,badarg}",
            "read_negative|{exception,error,badarg}",
            "read_wrong_ref|{exception,error,badarg}",
            "after_read_size|1",
            "write_bare_binary|{exception,error,badarg}",
            "write_byte|{exception,error,badarg}",
            "write_nested|{exception,error,badarg}",
            "write_improper|{exception,error,badarg}",
            "after_invalid_size|1",
            "write_late_badarg|{exception,error,badarg}",
            "partial_size|64",
        ],
        "OTP prim_buffer oracle changed: {otp}"
    );
    let actual = result_lines(&dream);
    assert_result_lines_match(
        &actual,
        &expected,
        &dream,
        "prim_buffer new/size/skip/write/read",
    );
}
