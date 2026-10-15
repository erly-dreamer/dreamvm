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
    lists:foreach(fun(N) ->
        Boundary = prim_buffer:new(),
        ok = prim_buffer:write(Boundary, lists:duplicate(N, <<6>>)),
        BoundarySize = prim_buffer:size(Boundary),
        BoundaryBytes = prim_buffer:read(Boundary, N),
        io:format("write_boundary_~p|~p~n", [N, {BoundarySize, BoundaryBytes =:= binary:copy(<<6>>, N), prim_buffer:size(Boundary)}]),
        BadBoundary = prim_buffer:new(),
        BadResult = guard(fun() -> prim_buffer:write(BadBoundary, lists:duplicate(N, <<7>>) ++ [bad]) end),
        BadSize = prim_buffer:size(BadBoundary),
        BadBytes = prim_buffer:read(BadBoundary, BadSize),
        io:format("write_bad_boundary_~p|~p~n", [N, {BadResult, BadSize, BadBytes =:= binary:copy(<<7>>, BadSize)}])
    end, [64, 65]),
    Large = prim_buffer:new(),
    ok = prim_buffer:write(Large, [binary:copy(<<42>>, 4096)]),
    [LargeHead] = prim_buffer:read_iovec(Large, 1000),
    io:format("large_head|~p~n", [{byte_size(LargeHead), binary:referenced_byte_size(LargeHead), prim_buffer:size(Large)}]),
    io:format("large_read|~p~n", [{byte_size(prim_buffer:read(Large, 2000)), prim_buffer:size(Large)}]),
    Accumulated = prim_buffer:new(),
    ok = prim_buffer:write(Accumulated, [binary:copy(<<1>>, 900)]),
    ok = prim_buffer:write(Accumulated, [binary:copy(<<2>>, 900)]),
    [AccumulatedHead] = prim_buffer:read_iovec(Accumulated, 1000),
    io:format("accumulated_head|~p~n", [{byte_size(AccumulatedHead), binary:referenced_byte_size(AccumulatedHead), prim_buffer:size(Accumulated)}]),
    Segmented = prim_buffer:new(),
    ok = prim_buffer:write(Segmented, [binary:copy(<<3>>, 1100), binary:copy(<<4>>, 1100)]),
    SegmentRead = prim_buffer:read_iovec(Segmented, 1500),
    io:format("segment_read|~p~n", [{[{byte_size(B), binary:referenced_byte_size(B)} || B <- SegmentRead], prim_buffer:size(Segmented)}]),
    BadSkip = prim_buffer:new(),
    ok = prim_buffer:write(BadSkip, [binary:copy(<<1>>, 900)]),
    io:format("skip_flush_badarg|~p~n", [guard(fun() -> prim_buffer:skip(BadSkip, 901) end)]),
    ok = prim_buffer:write(BadSkip, [binary:copy(<<2>>, 900)]),
    BadSkipRead = prim_buffer:read_iovec(BadSkip, 1000),
    io:format("skip_flush_segments|~p~n", [[{byte_size(B), binary:referenced_byte_size(B)} || B <- BadSkipRead]]),
    Find = prim_buffer:new(),
    ok = prim_buffer:write(Find, [binary:copy(<<7>>, 70000), <<8>>]),
    io:format("find_first|~p~n", [guard(fun() -> prim_buffer:find_byte_index(Find, 7) end)]),
    io:format("find_late|~p~n", [guard(fun() -> prim_buffer:find_byte_index(Find, 8) end)]),
    io:format("find_missing|~p~n", [guard(fun() -> prim_buffer:find_byte_index(Find, 9) end)]),
    io:format("find_negative|~p~n", [guard(fun() -> prim_buffer:find_byte_index(Find, -1) end)]),
    io:format("find_overflow|~p~n", [guard(fun() -> prim_buffer:find_byte_index(Find, 2147483648) end)]),
    FindFlush = prim_buffer:new(),
    ok = prim_buffer:write(FindFlush, [binary:copy(<<1>>, 900)]),
    io:format("find_flush_badarg|~p~n", [guard(fun() -> prim_buffer:find_byte_index(FindFlush, 256) end)]),
    ok = prim_buffer:write(FindFlush, [binary:copy(<<2>>, 900)]),
    FindFlushRead = prim_buffer:read_iovec(FindFlush, 1000),
    io:format("find_flush_segments|~p~n", [[{byte_size(B), binary:referenced_byte_size(B)} || B <- FindFlushRead]]),
    Advisory = prim_buffer:new(),
    io:format("try_lock_first|~p~n", [guard(fun() -> prim_buffer:try_lock(Advisory) end)]),
    io:format("try_lock_second|~p~n", [guard(fun() -> prim_buffer:try_lock(Advisory) end)]),
    io:format("try_lock_wrong_ref|~p~n", [guard(fun() -> prim_buffer:try_lock(make_ref()) end)]),
    io:format("unlock_held|~p~n", [guard(fun() -> prim_buffer:unlock(Advisory) end)]),
    io:format("try_lock_again|~p~n", [guard(fun() -> prim_buffer:try_lock(Advisory) end)]),
    io:format("unlock_again|~p~n", [guard(fun() -> prim_buffer:unlock(Advisory) end)]),
    io:format("unlock_unheld|~p~n", [guard(fun() -> prim_buffer:unlock(Advisory) end)]),
    io:format("unlock_wrong_ref|~p~n", [guard(fun() -> prim_buffer:unlock(make_ref()) end)]),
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
            "write_boundary_64|{64,true,0}",
            "write_bad_boundary_64|{{exception,error,badarg},64,true}",
            "write_boundary_65|{65,true,0}",
            "write_bad_boundary_65|{{exception,error,badarg},64,true}",
            "large_head|{1000,4096,3096}",
            "large_read|{2000,1096}",
            "accumulated_head|{1000,1800,800}",
            "segment_read|{[{1100,1100},{400,400}],700}",
            "skip_flush_badarg|{exception,error,badarg}",
            "skip_flush_segments|[{900,900},{100,100}]",
            "find_first|{return,{ok,0}}",
            "find_late|{return,{ok,70000}}",
            "find_missing|{return,not_found}",
            "find_negative|{exception,error,badarg}",
            "find_overflow|{exception,error,badarg}",
            "find_flush_badarg|{exception,error,badarg}",
            "find_flush_segments|[{900,900},{100,100}]",
            "try_lock_first|{return,acquired}",
            "try_lock_second|{return,busy}",
            "try_lock_wrong_ref|{exception,error,badarg}",
            "unlock_held|{return,ok}",
            "try_lock_again|{return,acquired}",
            "unlock_again|{return,ok}",
            "unlock_unheld|{exception,error,lock_order_violation}",
            "unlock_wrong_ref|{exception,error,badarg}",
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
