//! Differential: how trace flags pass to other processes and the `procs`
//! events that report it, DREAM vs pinned OTP 29. Each case stops its
//! processes one at a time, so the order of their trace events is fixed.

#[allow(unused_imports)]
use crate::support;

use support::{erlc, otp_root, tempdir};

const PROBE_SRC: &str = r#"-module(dream_trace_inherit_probe).
-export([main/0, child/0]).

%% Trace inheritance and process `procs` events: `spawn`/`spawned` with their
%% `link`/`getting_linked` (`erl_create_process`), `set_on_spawn` and
%% `set_on_first_spawn`, `set_on_link` and `set_on_first_link` at `link/1`
%% (`sig_enqueue_trace`), `getting_unlinked`, `new_processes` defaults of the
%% legacy session and of a session (`erts_change_new_procs_tracing`), and
%% `trace_info/2` on another process.

line(Label, Value) -> io:format("~s -> ~0p~n", [Label, Value]).
norm_flags({flags, L}) when is_list(L) -> {flags, lists:sort(L)};
norm_flags(X) -> X.

tracer() -> spawn(fun() -> loop([]) end).
loop(Acc) ->
    receive
        {get, From} -> From ! {events, lists:reverse(Acc)}, loop([]);
        T when element(1, T) =:= trace -> loop([T | Acc])
    end.
events(T, Pids) ->
    [begin R = erlang:trace_delivered(P), receive {trace_delivered, P, R} -> ok end end || P <- Pids],
    T ! {get, self()},
    receive {events, E} -> E end.

%% Pids reduced to roles.
shape(Roles, T) when is_tuple(T) -> list_to_tuple([shape(Roles, E) || E <- tuple_to_list(T)]);
shape(Roles, L) when is_list(L) -> [shape(Roles, E) || E <- L];
shape(Roles, P) when is_pid(P) -> proplists:get_value(P, Roles, pid);
shape(_, X) -> X.

child() -> receive stop -> ok end.

main() ->
    Me = self(),
    %% spawn and spawned events, and set_on_spawn.
    T1 = tracer(),
    P1 = spawn(fun() -> receive go -> C = spawn(?MODULE, child, []), Me ! {child, C}, receive stop -> ok end end end),
    1 = erlang:trace(P1, true, [procs, set_on_spawn, {tracer, T1}]),
    P1 ! go,
    C1 = receive {child, X1} -> X1 end,
    line("child_flags", norm_flags(erlang:trace_info(C1, flags))),
    line("child_tracer", shape([{T1, tracer}], erlang:trace_info(C1, tracer))),
    P1 ! stop, timer:sleep(50),
    C1 ! stop, timer:sleep(50),
    line("spawn_events", shape([{P1, p1}, {C1, c1}], events(T1, [P1, C1]))),

    %% set_on_link applies when the process later calls link/1.
    T2 = tracer(),
    Other = spawn(?MODULE, child, []),
    P2 = spawn(fun() -> receive go -> link(Other), Me ! linked, receive stop -> ok end end end),
    1 = erlang:trace(P2, true, [procs, set_on_link, {tracer, T2}]),
    P2 ! go,
    receive linked -> ok end,
    line("linked_flags", norm_flags(erlang:trace_info(Other, flags))),
    line("link_events", shape([{P2, p2}, {Other, other}], events(T2, [P2, Other]))),
    P2 ! stop, Other ! stop,

    %% set_on_first_link is used up by the first link.
    T3 = tracer(),
    O1 = spawn(?MODULE, child, []), O2 = spawn(?MODULE, child, []),
    P3 = spawn(fun() -> receive go -> link(O1), link(O2), Me ! linked, receive stop -> ok end end end),
    1 = erlang:trace(P3, true, [procs, set_on_first_link, {tracer, T3}]),
    P3 ! go,
    receive linked -> ok end,
    line("first_link_flags", [norm_flags(erlang:trace_info(P3, flags)), norm_flags(erlang:trace_info(O1, flags)), norm_flags(erlang:trace_info(O2, flags))]),
    P3 ! stop, O1 ! stop, O2 ! stop,

    %% new_processes defaults.
    T4 = tracer(),
    line("new_on", erlang:trace(new_processes, true, [procs, {tracer, T4}])),
    line("new_flags", [norm_flags(erlang:trace_info(new, flags)), norm_flags(erlang:trace_info(new_processes, flags))]),
    line("new_tracer", shape([{T4, tracer}], erlang:trace_info(new, tracer))),
    N = spawn(?MODULE, child, []),
    line("newborn_flags", norm_flags(erlang:trace_info(N, flags))),
    line("new_off", erlang:trace(new_processes, false, [all])),
    N2 = spawn(?MODULE, child, []),
    line("after_off_flags", norm_flags(erlang:trace_info(N2, flags))),
    N ! stop, N2 ! stop, timer:sleep(50),
    line("new_events", shape([{N, n}, {N2, n2}], events(T4, [N]))),

    %% trace_info of another process.
    T5 = tracer(),
    Q = spawn(?MODULE, child, []),
    1 = erlang:trace(Q, true, [send, 'receive', running, {tracer, T5}]),
    line("other_flags", norm_flags(erlang:trace_info(Q, flags))),
    line("other_tracer", shape([{T5, tracer}], erlang:trace_info(Q, tracer))),
    line("other_bad_item", try erlang:trace_info(Q, bogus) catch C:R -> {C, R} end),
    Q ! stop, timer:sleep(20),
    line("dead_flags", norm_flags(erlang:trace_info(Q, flags))),
    %% spawn_link from a traced parent, and a fun.
    T6 = tracer(),
    P6 = spawn(fun() -> receive go ->
        Kid = spawn_link(fun() -> receive stop -> ok end end),
        Me ! {child, Kid}, receive stop -> ok end end end),
    1 = erlang:trace(P6, true, [procs, set_on_first_spawn, {tracer, T6}]),
    P6 ! go,
    C6 = receive {child, X6} -> X6 end,
    line("first_spawn_flags", [norm_flags(erlang:trace_info(P6, flags)), norm_flags(erlang:trace_info(C6, flags))]),
    P6 ! stop, timer:sleep(50),
    C6 ! stop, timer:sleep(50),
    line("spawn_link_events", [case E of
                                   {trace, _, spawn, _, {erlang, apply, [F, []]}} when is_function(F) ->
                                       setelement(5, shape([{P6, p6}, {C6, c6}], E), fun_mfa);
                                   {trace, _, spawned, _, {erlang, apply, [F, []]}} when is_function(F) ->
                                       setelement(5, shape([{P6, p6}, {C6, c6}], E), fun_mfa);
                                   _ -> shape([{P6, p6}, {C6, c6}], E)
                               end || E <- events(T6, [P6, C6])]),

    %% Turning some new_processes and new_ports flags off keeps the rest.
    T7 = tracer(),
    0 = erlang:trace(new_processes, true, [procs, send, {tracer, T7}]),
    0 = erlang:trace(new_processes, false, [send]),
    line("partial_new_procs", norm_flags(erlang:trace_info(new_processes, flags))),
    0 = erlang:trace(new_processes, false, [all]),
    0 = erlang:trace(new_ports, true, [ports, send, {tracer, T7}]),
    0 = erlang:trace(new_ports, false, [send]),
    line("partial_new_ports", norm_flags(erlang:trace_info(new_ports, flags))),
    0 = erlang:trace(new_ports, false, [all]),

    %% A session's new_processes default.
    T8 = tracer(),
    S8 = trace:session_create(inherit_s8, T8, []),
    line("session_new", trace:process(S8, new_processes, true, [procs])),
    line("session_new_flags", [norm_flags(trace:info(S8, new_processes, flags)), norm_flags(erlang:trace_info(new_processes, flags))]),
    N8 = spawn(?MODULE, child, []),
    line("session_newborn", [norm_flags(trace:info(S8, N8, flags)), norm_flags(erlang:trace_info(N8, flags))]),
    N8 ! stop, timer:sleep(20),
    line("session_new_events", shape([{N8, n8}], events(T8, [N8]))),
    trace:session_destroy(S8),
    halt(0).
"#;

#[test]
fn trace_inheritance_matches_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let code_dir = tempdir("trace-inheritance");
    erlc(
        &otp_root.join("bin").join("erlc"),
        &code_dir,
        &[("dream_trace_inherit_probe", PROBE_SRC)],
    );
    support::assert_erl_eval_matches_otp(
        "trace inheritance",
        &otp_root,
        &code_dir,
        &[],
        "dream_trace_inherit_probe:main().",
        &[],
        25,
    );
}
