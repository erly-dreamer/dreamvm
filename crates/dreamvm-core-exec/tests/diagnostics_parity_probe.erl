-module(diagnostics_parity_probe).
%% Diagnostic and introspection results that pinned OTP and DREAM must agree
%% on. Each check returns `true`; the Rust driver runs every check on DREAM and
%% on the pinned OTP.
-export([error_args/0, backtrace_depth_cap/0, ets_count/0, system_version/0,
         system_architecture/0, system_logger_readback/0,
         trace_modifiers_keep_tracer/0, seq_trace_timestamps/0,
         receive_trace_large_message/0, trace_flag_updates/0,
         session_destroy_handles/0, logger_self_fallback/0,
         message_false_suppresses/0]).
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

%% Sequential trace events carry the timestamp the token asks for as a fourth
%% element: a `now` tuple, a monotonic integer, or a `{Monotonic, Unique}`.
seq_trace_timestamps() ->
    Self = self(),
    Tracer = spawn(fun() -> forward(Self) end),
    _ = erlang:system_flag(sequential_tracer, Tracer),
    Shapes = [{Mode, seq_event_shapes(Mode)}
              || Mode <- [none, timestamp, monotonic_timestamp,
                          strict_monotonic_timestamp]],
    _ = erlang:system_flag(sequential_tracer, false),
    exit(Tracer, kill),
    [{none, [{print, none}, {receive_, none}, {send, none}]},
     {timestamp, [{print, now}, {receive_, now}, {send, now}]},
     {monotonic_timestamp, [{print, mono}, {receive_, mono}, {send, mono}]},
     {strict_monotonic_timestamp,
      [{print, strict}, {receive_, strict}, {send, strict}]}] = Shapes,
    true.

seq_event_shapes(Mode) ->
    P = spawn(fun() -> receive _ -> ok end end),
    _ = erlang:seq_trace(label, 7),
    [_ = erlang:seq_trace(F, true) || F <- [send, 'receive', print]],
    [_ = erlang:seq_trace(Mode, true) || Mode =/= none],
    P ! hi,
    _ = erlang:seq_trace_print(probe),
    Child = spawn(fun() -> ok end),
    _ = erlang:seq_trace(sequential_trace_token, []),
    true = is_pid(Child),
    usort(collect_shapes([])).

collect_shapes(Acc) ->
    receive
        {event, E} -> collect_shapes([event_shape(E) | Acc])
    after 200 -> Acc
    end.

event_shape({seq_trace, 7, Info}) -> {kind(Info), none};
event_shape({seq_trace, 7, Info, Ts}) -> {kind(Info), stamp(Ts)}.

kind(Info) ->
    case element(1, Info) of
        'receive' -> receive_;
        K -> K
    end.

stamp({A, B, C}) when is_integer(A), is_integer(B), is_integer(C) -> now;
stamp({M, U}) when is_integer(M), is_integer(U) -> strict;
stamp(M) when is_integer(M) -> mono.

forward(To) -> receive E -> To ! {event, E}, forward(To) end.

usort([]) -> [];
usort([H | T]) -> insert(H, usort(T)).

insert(X, []) -> [X];
insert(X, [X | _] = L) -> L;
insert(X, [H | T]) when X > H -> [H | insert(X, T)];
insert(X, L) -> [X | L].

%% A receive match spec's `{message, X}` keeps a term too large for the
%% space reserved for its evaluation.
receive_trace_large_message() ->
    Big = seq(3000),
    Self = self(),
    Tracer = spawn(fun() -> forward(Self) end),
    P = spawn(fun() -> receive go -> self() ! hi, receive hi -> ok end end end),
    _ = erlang:trace_pattern('receive', [{['_', '_', hi], [], [{message, Big}]}], []),
    1 = erlang:trace(P, true, ['receive', {tracer, Tracer}]),
    P ! go,
    Big = receive_extra(P),
    _ = erlang:trace_pattern('receive', true, []),
    exit(Tracer, kill),
    true.

receive_extra(P) ->
    receive
        {event, {trace, P, 'receive', hi, Extra}} -> Extra;
        {event, {trace, P, 'receive', hi}} -> no_extra;
        {event, _} -> receive_extra(P)
    after 2000 -> timeout
    end.

seq(0) -> [];
seq(N) -> seq(N - 1) ++ [N].

%% `all` covers the modifier flags too, and timestamp kinds accumulate.
trace_flag_updates() ->
    {[], false} = flags_after([{true, [send, silent]}, {false, [all]}]),
    {[monotonic_timestamp, send, timestamp], true} =
        flags_after([{true, [send, timestamp]}, {true, [monotonic_timestamp]}]),
    {[monotonic_timestamp, send], true} =
        flags_after([{true, [send, timestamp]}, {true, [monotonic_timestamp]},
                     {false, [timestamp]}]),
    {[send, strict_monotonic_timestamp, timestamp], true} =
        flags_after([{true, [send, strict_monotonic_timestamp, timestamp]}]),
    {All, true} = flags_after([{true, [all]}]),
    true = [arity, monotonic_timestamp, return_to, scheduler_id, silent,
            strict_monotonic_timestamp, timestamp] -- All =:= [],
    true.

flags_after(Steps) ->
    Tracer = spawn(fun sink/0),
    P = spawn(fun sink/0),
    [erlang:trace(P, How, Flags ++ [{tracer, Tracer} || How])
     || {How, Flags} <- Steps],
    {flags, Flags} = erlang:trace_info(P, flags),
    {usort(Flags), erlang:trace_info(P, tracer) =:= {tracer, Tracer}}.

%% `trace_session_destroy/1` destroys only the session a handle names: a
%% strong handle with another reference or a weak one with another name is a
%% `badarg`, a strong handle of a destroyed session answers `false`, and a
%% weak handle of one is a `badarg`.
session_destroy_handles() ->
    S = erts_internal:trace_session_create(destroy_probe, self(), []),
    {_, {Name, Weak}} = S,
    {badarg, badarg, true, false} =
        {destroy_result({make_ref(), element(2, S)}), destroy_result({other_name, Weak}),
         destroy_result(S), destroy_result(S)},
    W = erts_internal:trace_session_create(destroy_weak, self(), []),
    {_, WeakHandle} = W,
    {true, badarg, false} =
        {destroy_result(WeakHandle), destroy_result(WeakHandle), destroy_result(W)},
    _ = Name,
    true.

destroy_result(Handle) ->
    try erts_internal:trace_session_destroy(Handle) catch error:R -> R end.

%% A report whose exited system logger falls back to the registered `logger`
%% is dropped when that process sent it: the setting becomes `logger` and the
%% process gets no message.
logger_self_fallback() ->
    Real = whereis(logger),
    _ = Real =/= undefined andalso unregister(logger),
    {Dead, Ref} = spawn_monitor(fun() -> ok end),
    receive {'DOWN', Ref, process, Dead, _} -> ok end,
    true = register(logger, self()),
    Old = erlang:system_flag(system_logger, Dead),
    _ = erlang:system_flag(cpu_topology, undefined),
    Got = receive {log, _, _, _, _} -> received after 200 -> dropped end,
    Result = {erlang:system_info(system_logger), Got},
    true = unregister(logger),
    _ = Real =/= undefined andalso register(logger, Real),
    _ = erlang:system_flag(system_logger, Old),
    {logger, dropped} = Result,
    true.

%% A send or receive match spec answering `{message, false}` reports nothing;
%% with the patterns back on, the same traffic is reported.
message_false_suppresses() ->
    Off = [{'_', [], [{message, false}]}],
    [] = traced_traffic(Off),
    [_ | _] = traced_traffic(true),
    _ = erlang:trace_pattern(send, true, []),
    _ = erlang:trace_pattern('receive', true, []),
    true.

traced_traffic(Pattern) ->
    Self = self(),
    Tracer = spawn(fun() -> forward(Self) end),
    P = spawn(fun() -> receive go -> Self ! hi, self() ! x, receive x -> ok end end end),
    _ = erlang:trace_pattern(send, Pattern, []),
    _ = erlang:trace_pattern('receive', Pattern, []),
    1 = erlang:trace(P, true, [send, 'receive', {tracer, Tracer}]),
    P ! go,
    receive hi -> ok end,
    Events = collect_events([]),
    exit(Tracer, kill),
    Events.

collect_events(Acc) ->
    receive {event, E} -> collect_events([E | Acc]) after 200 -> Acc end.
