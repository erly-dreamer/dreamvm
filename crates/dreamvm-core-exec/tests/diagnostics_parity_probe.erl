-module(diagnostics_parity_probe).
%% Diagnostic and introspection results that pinned OTP and DREAM must agree
%% on. Each check returns `true`; the Rust driver runs every check on DREAM and
%% on the pinned OTP.
-export([error_args/0, backtrace_depth_cap/0, ets_count/0, system_version/0,
         system_architecture/0, system_logger_readback/0,
         trace_modifiers_keep_tracer/0]).
-compile({no_inline, [id/1]}).

id(X) -> X.

%% The top frame of `error/2,3` reports `Args` when it is a list and the
%% function's arity for any other term, `none` included.
error_args() ->
    [{f, 2}, {f, 2}, {f, [1, 2]}, {f, 2}, {f, [a | b]}, {f, []}] =
        [top(fun f/2, A) || A <- [none, bar, [1, 2], 42, [a | b], []]],
    [{g, 2}, {g, 2}, {g, [a | b]}] =
        [top(fun g/2, A) || A <- [none, bar, [a | b]]],
    true.

f(A, _) -> erlang:error(r, id(A)).
g(A, _) -> erlang:error(r, id(A), []).

top(Fun, A) ->
    try Fun(A, x) of
        _ -> no_error
    catch
        error:r:Stack ->
            {?MODULE, Name, Third, _} = hd(Stack),
            {Name, Third}
    end.

%% `system_flag(backtrace_depth, N)` keeps at most 64 frames.
backtrace_depth_cap() ->
    Old = erlang:system_flag(backtrace_depth, 100),
    64 = erlang:system_flag(backtrace_depth, 1 bsl 40),
    64 = erlang:system_flag(backtrace_depth, Old),
    true.

%% `system_info(ets_count)` counts live tables.
ets_count() ->
    Before = erlang:system_info(ets_count),
    T = ets:new(probe_count, []),
    During = erlang:system_info(ets_count),
    true = ets:delete(T),
    After = erlang:system_info(ets_count),
    {1, 0} = {During - Before, After - Before},
    true.

%% `system_version` reports the scheduler counts the direct keys report.
system_version() ->
    Online = erlang:system_info(schedulers_online),
    Online = erlang:system_flag(schedulers_online, 1),
    Narrow = smp_tag(),
    1 = erlang:system_flag(schedulers_online, Online),
    _ = smp_tag(),
    contains(Narrow, ":1]").

smp_tag() ->
    Version = erlang:system_info(system_version),
    Tag = "[smp:" ++ integer_to_list(erlang:system_info(schedulers)) ++ ":"
        ++ integer_to_list(erlang:system_info(schedulers_online)) ++ "]",
    true = contains(Version, Tag),
    Tag.

contains(_, []) -> true;
contains([], _) -> false;
contains([_ | T] = S, Sub) -> prefix(Sub, S) orelse contains(T, Sub).

prefix([], _) -> true;
prefix([C | A], [C | B]) -> prefix(A, B);
prefix(_, _) -> false.

%% The build target, as an atom the driver compares across both runtimes.
system_architecture() ->
    list_to_atom(erlang:system_info(system_architecture)).

%% `system_logger` reads back the stored process even after it has exited.
system_logger_readback() ->
    {Dead, Ref} = spawn_monitor(fun() -> ok end),
    receive {'DOWN', Ref, process, Dead, _} -> ok end,
    Old = erlang:system_flag(system_logger, Dead),
    Dead = erlang:system_info(system_logger),
    Dead = erlang:system_flag(system_logger, Old),
    true.

%% A process keeps its tracer while a modifier flag is left after its last
%% event flag is turned off.
trace_modifiers_keep_tracer() ->
    Tracer = spawn(fun sink/0),
    [{[M], true} = keep_after_send_off(Tracer, M)
     || M <- [silent, timestamp, set_on_spawn, arity, return_to, scheduler_id,
              monotonic_timestamp]],
    {[], false} = keep_after_send_off(Tracer, none),
    true.

keep_after_send_off(Tracer, Modifier) ->
    P = spawn(fun sink/0),
    Extra = [M || M <- [Modifier], M =/= none],
    1 = erlang:trace(P, true, [send, {tracer, Tracer} | Extra]),
    1 = erlang:trace(P, false, [send]),
    {flags, Flags} = erlang:trace_info(P, flags),
    {Flags, erlang:trace_info(P, tracer) =:= {tracer, Tracer}}.

sink() -> receive _ -> sink() end.
