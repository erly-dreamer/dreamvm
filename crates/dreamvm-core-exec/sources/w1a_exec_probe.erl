%% Guest probes for the exec/BIF audit fixes; each returns `true` when the
%% observable behaviour matches OTP.
-module(w1a_exec_probe).
-export([
    raise_depth_and_shapes/0,
    raise_rejects_bad_stacktraces/0,
    dt_tag_arguments/0,
    bs_error_keeps_location/0,
    statistics_shapes/0,
    memory_shapes/0,
    wall_time_extent/0,
    marker/0
]).

id(X) -> X.

%% Local, as the probe runs without the `lists` module loaded.
all(_, []) -> true;
all(Pred, [H | T]) -> Pred(H) andalso all(Pred, T).

%% Stock OTP 29: `[{demo,first,0,[]},{demo,second,1,[]}]` at depth 2.
raise_depth_and_shapes() ->
    Old = erlang:system_flag(backtrace_depth, 2),
    Frames = id([{demo, first, 0}, {demo, second, 1, []}, {demo, third, 2, []}]),
    Capped = (try erlang:raise(error, audit_reason, Frames) catch error:audit_reason:S -> S end),
    erlang:system_flag(backtrace_depth, Old),
    F = fun() -> ok end,
    Short = id([{F, [1]}, {demo, f, 1, [{line, 3}]}]),
    Kept = (try erlang:raise(error, r, Short) catch error:r:S2 -> S2 end),
    Capped =:= [{demo, first, 0, []}, {demo, second, 1, []}] andalso
        Kept =:= [{F, [1], []}, {demo, f, 1, [{line, 3}]}].

raise_rejects_bad_stacktraces() ->
    Bad = [
        [bad],
        [{m, f}],
        [{m, f, 1, notalist}],
        [{m, 1, 1, []}],
        [{m, f, 1, []} | improper]
    ],
    all(fun(S) -> erlang:raise(error, r, id(S)) =:= badarg end, Bad).

dt_tag_arguments() ->
    true = erlang:dt_spread_tag(true),
    true = erlang:dt_spread_tag(false),
    true = erlang:dt_restore_tag(true),
    badarg(fun() -> erlang:dt_spread_tag(id(sure)) end) andalso
        badarg(fun() -> erlang:dt_restore_tag(id(false)) end) andalso
        badarg(fun() -> erlang:dt_restore_tag(id({0, nil})) end).

badarg(F) ->
    try F() of
        _ -> false
    catch
        error:badarg -> true
    end.

bs_error_keeps_location() ->
    X = id(foo),
    try <<X/binary>> of
        _ -> false
    catch
        error:badarg:Stack ->
            case Stack of
                [{?MODULE, bs_error_keeps_location, 0, [{file, _}, {line, _}, {error_info, #{module := erl_erts_errors}}]} | _] ->
                    true;
                _ ->
                    Stack
            end
    end.

statistics_shapes() ->
    {C, R, 0} = statistics(garbage_collection),
    {In, Out} = statistics(reductions),
    {Wc, _} = statistics(wall_clock),
    {Cs, 0} = statistics(context_switches),
    is_integer(C) andalso C >= 0 andalso is_integer(R) andalso is_integer(In) andalso
        is_integer(Out) andalso is_integer(Wc) andalso is_integer(Cs).

memory_shapes() ->
    M = erlang:memory(),
    all(fun({_, B}) -> is_integer(B) andalso B >= 0 end, M) andalso
        is_integer(erlang:memory(total)).

%% Rows are the schedulers, the dirty CPU schedulers, then (for `_all`) the
%% dirty IO schedulers, numbered in that order.
wall_time_extent() ->
    erlang:system_flag(scheduler_wall_time, true),
    Normal = erlang:system_info(schedulers),
    DirtyCpu = erlang:system_info(dirty_cpu_schedulers),
    DirtyIo = erlang:system_info(dirty_io_schedulers),
    Cpu = statistics(scheduler_wall_time),
    All = statistics(scheduler_wall_time_all),
    erlang:system_flag(scheduler_wall_time, false),
    length(Cpu) =:= Normal + DirtyCpu andalso
        length(All) =:= Normal + DirtyCpu + DirtyIo andalso
        [Id || {Id, _, _} <- All] -- lists:seq(1, Normal + DirtyCpu + DirtyIo) =:= [].

marker() -> true.
