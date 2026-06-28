%% Fixture: a polymorphic tail fun-call must leave NO caller frame in the
%% live stacktrace -- the `call_fun | deallocate | return` triple is fused into
%% the C BEAM `i_call_fun_last` tail call (see dreamvm-ir `fuse_call_fun_last`).
%%
%% `drive/2` invokes `Fun(99)` in tail position inside a `case`. The fun is
%% polymorphic (two call sites pass different funs), so the compiler emits a
%% generic `call_fun` + `deallocate 1` + `return` rather than specialising it to
%% a direct `call_last`. Pre-fix DREAM ran the non-tail `call_fun`, leaving a
%% stale `drive/2` `ReturnFrame` on the stack -> the live stacktrace captured
%% from `capture/0` (reached via the tail fun-call) leaked a `drive/2` frame.
%% OTP 29.0.1 yields no such frame.
%%
%% Compiled against the mise.toml-pinned OTP (29.0.1); committed pre-built,
%% NOT a shared dreamvm-test-fixtures entry, untouched by `gen-fixtures`.
%%
%% OTP 29.0.1 oracle (verified live): result() -> clean
-module(call_fun_last_stacktrace).
-export([result/0, drive/2]).

result() ->
    Frames = drive(go, fun(_) -> capture() end),
    %% Second call site with a different fun keeps `drive`'s fun-call
    %% polymorphic (the compiler cannot specialise it to a direct call).
    _ = drive(go, fun(_) -> other() end),
    has_drive_frame(Frames).

drive(Tag, Fun) ->
    case classify(Tag) of
        go -> Fun(99);
        _ -> exit(bad)
    end.

classify(go) -> go;
classify(_) -> stop.

capture() ->
    {current_stacktrace, St} = erlang:process_info(self(), current_stacktrace),
    St.

other() -> nope.

has_drive_frame([]) -> clean;
has_drive_frame([Frame | Rest]) ->
    case element(2, Frame) of
        drive -> leaked;
        _ -> has_drive_frame(Rest)
    end.
