//! Differential: port tracing, DREAM vs pinned OTP 29.
//!
//! `trace_port_lifecycle:run/0` (a committed `.beam` fixture) checks the future
//! Port trace default, inherited flags and tracer, the original `open` and
//! `closed` events, raw control `send` bytes and disabling. The probe adds an
//! explicit `erlang:trace(Port, true, [ports])` session with link and unlink
//! events, `new_ports` inheritance, switching it off, and a bad flag. Port
//! and pid identities are reduced to shapes so the two runtimes compare term
//! for term. The `tcp_inet` driver performs no socket traffic.
//!
//! `port_trace_events_match_pinned_otp` traces a `/bin/cat` port instead, so it
//! runs without `tcp_inet`: every `ports`, `send` and `'receive'` event of a
//! traced port (link, unlink, command, data, connect, close, exit), `new_ports`
//! inheritance, `trace_info/2` on a port and `new_ports`, a dead port, and a
//! second tracer, in OTP's order (`erl_trace.c` `trace_port*`, `io.c`).
//!
//! `port_trace_edges_match_pinned_otp` covers the rest of `erl_trace.c`'s
//! port rules. `port_control/3` reports its request and the spawn driver's
//! refusal, and `port_call/3` reports nothing. A session with its `send`
//! pattern off sees no port `send`. A command's `'receive'` precedes the echo
//! the port reads back. The test also checks the three timestamp kinds, a
//! port as tracer, data for an owner that has exited (not traced) and the
//! Latin-1 name of the `open` event.

#[allow(unused_imports)]
use crate::support;

use support::{erlc, otp_root, tempdir};

const PROBE_SRC: &str = r#"-module(dream_port_trace_probe).
-export([main/0]).

line(Label, Value) -> io:format("~s -> ~0p~n", [Label, Value]).

%% Replace runtime identities with stable shapes so the two runtimes compare.
shape(Me, Port, T) when is_tuple(T) ->
    list_to_tuple([shape(Me, Port, E) || E <- tuple_to_list(T)]);
shape(Me, _Port, Me) -> tracer;
shape(_Me, Port, Port) -> port;
shape(_Me, _Port, X) when is_pid(X) -> pid;
shape(_Me, _Port, X) when is_port(X) -> other_port;
shape(_Me, _Port, X) when is_reference(X) -> ref;
shape(_Me, _Port, X) -> X.

drain(Me, Port, Acc) ->
    receive
        {trace, _, _, _} = T -> drain(Me, Port, [shape(Me, Port, T) | Acc]);
        {trace, _, _, _, _} = T -> drain(Me, Port, [shape(Me, Port, T) | Acc]);
        {trace, _, _, _, _, _} = T -> drain(Me, Port, [shape(Me, Port, T) | Acc])
    after 200 -> lists:reverse(Acc)
    end.

main() ->
    Me = self(),
    line("lifecycle", trace_port_lifecycle:run()),
    %% Trace a port explicitly: open/closed plus link and unlink events.
    P1 = erlang:open_port({spawn, "tcp_inet"}, [binary]),
    line("trace_one", erlang:trace(P1, true, [ports, {tracer, Me}])),
    line("flags_one", erlang:trace_info(P1, flags)),
    true = link(P1),
    true = unlink(P1),
    true = erlang:port_close(P1),
    line("events_one", drain(Me, P1, [])),
    %% `new_ports` tracing is inherited by ports opened afterwards.
    line("new_ports", erlang:trace(new_ports, true, [ports, {tracer, Me}])),
    line("new_ports_flags", erlang:trace_info(new_ports, flags)),
    P2 = erlang:open_port({spawn, "tcp_inet"}, [binary]),
    line("inherited_flags", erlang:trace_info(P2, flags)),
    true = erlang:port_close(P2),
    line("events_new", drain(Me, P2, [])),
    line("new_ports_off", erlang:trace(new_ports, false, [ports])),
    P3 = erlang:open_port({spawn, "tcp_inet"}, [binary]),
    line("flags_after_off", erlang:trace_info(P3, flags)),
    true = erlang:port_close(P3),
    line("events_after_off", drain(Me, P3, [])),
    %% `all_ports` trace-flag matching and a bad flag.
    line("bad_flag", try erlang:trace(P3, true, [no_such_flag]) catch C:R -> {C, R} end),
    halt(0).
"#;

#[test]
fn port_tracer_lifecycle_matches_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let code_dir = tempdir("port-trace-lifecycle");
    erlc(
        &otp_root.join("bin").join("erlc"),
        &code_dir,
        &[("dream_port_trace_probe", PROBE_SRC)],
    );
    std::fs::write(
        code_dir.join("trace_port_lifecycle.beam"),
        dreamvm_test_support::fixtures::fixture_bytes("trace_port_lifecycle"),
    )
    .expect("stage fixture");
    support::assert_erl_eval_matches_otp(
        "port tracer lifecycle",
        &otp_root,
        &code_dir,
        &[],
        "dream_port_trace_probe:main().",
        &[],
        12,
    );
}

const EVENTS_SRC: &str = r#"-module(dream_port_trace_events).
-export([main/0]).

line(Label, Value) -> io:format("~s -> ~0p~n", [Label, Value]).

shape(Me, Port, T) when is_tuple(T) ->
    list_to_tuple([shape(Me, Port, E) || E <- tuple_to_list(T)]);
shape(Me, _Port, Me) -> me;
shape(_Me, Port, Port) -> port;
shape(_Me, _Port, X) when is_pid(X) -> pid;
shape(_Me, _Port, X) when is_port(X) -> other_port;
shape(_Me, _Port, X) -> X.

%% Every trace message of `Port`, in arrival order, once the trace is delivered.
events(Me, Port) ->
    Ref = erlang:trace_delivered(all),
    receive {trace_delivered, all, Ref} -> ok end,
    drain(Me, Port, []).
drain(Me, Port, Acc) ->
    receive
        T when element(1, T) =:= trace, element(2, T) =:= Port ->
            drain(Me, Port, [shape(Me, Port, T) | Acc])
    after 0 -> lists:reverse(Acc)
    end.

open() -> open_port({spawn_executable, "/bin/cat"}, [binary, use_stdio]).

main() ->
    Me = self(),
    P = open(),
    line("trace_one", erlang:trace(P, true, [ports, send, 'receive', {tracer, Me}])),
    line("flags_one", erlang:trace_info(P, flags)),
    line("tracer_one", shape(Me, P, erlang:trace_info(P, tracer))),
    line("bad_item", try erlang:trace_info(P, session) catch C0:R0 -> {C0, R0} end),
    true = unlink(P),
    true = link(P),
    true = link(P),
    true = port_command(P, <<"abc">>),
    receive {P, {data, <<"abc">>}} -> ok end,
    P ! {Me, {command, <<"de">>}},
    receive {P, {data, <<"de">>}} -> ok end,
    true = erlang:port_connect(P, Me),
    P ! {Me, close},
    receive {P, closed} -> ok end,
    line("events_one", events(Me, P)),
    line("dead_trace", try erlang:trace(P, true, [ports]) catch C1:R1 -> {C1, R1} end),
    line("dead_info", erlang:trace_info(P, flags)),

    %% `exit(Port, Reason)` and `port_close/1`.
    Q = open(),
    true = unlink(Q),
    1 = erlang:trace(Q, true, [ports, 'receive']),
    true = exit(Q, kaboom),
    line("events_exit", events(Me, Q)),
    Q2 = open(),
    1 = erlang:trace(Q2, true, [ports, 'receive', send]),
    true = erlang:port_close(Q2),
    line("events_close", events(Me, Q2)),

    %% Linked processes exiting: a normal non-owner only reports the request;
    %% the owner's exit closes the port.
    Owner = spawn(fun() ->
        O0 = open(),
        1 = erlang:trace(O0, true, [ports, 'receive', {tracer, Me}]),
        Me ! {port, O0},
        receive go -> exit(owner_done) end
    end),
    O = receive {port, Port0} -> Port0 end,
    Linker = spawn(fun() -> true = link(O), Me ! linked, receive go -> ok end end),
    receive linked -> ok end,
    LRef = monitor(process, Linker),
    Linker ! go,
    receive {'DOWN', LRef, _, _, _} -> ok end,
    ORef = monitor(process, Owner),
    Owner ! go,
    receive {'DOWN', ORef, _, _, _} -> ok end,
    line("events_linked_exit", events(Me, O)),

    %% Switching flags off, and a second tracer while the first is alive.
    S = open(),
    1 = erlang:trace(S, true, [ports, send, timestamp]),
    line("flags_ts", erlang:trace_info(S, flags)),
    1 = erlang:trace(S, false, [send, timestamp]),
    line("flags_off", erlang:trace_info(S, flags)),
    Other = spawn(fun() -> receive stop -> ok end end),
    line("second_tracer", try erlang:trace(S, true, [ports, {tracer, Other}]) catch C2:R2 -> {C2, R2} end),
    line("tracer_kept", shape(Me, S, erlang:trace_info(S, tracer))),
    1 = erlang:trace(S, false, [all]),
    line("flags_cleared", erlang:trace_info(S, flags)),
    Other ! stop,
    true = erlang:port_close(S),
    line("events_off", events(Me, S)),

    %% `new_ports` inheritance and the `ports` spec.
    line("new_ports", erlang:trace(new_ports, true, [ports, {tracer, Me}])),
    line("new_ports_flags", erlang:trace_info(new_ports, flags)),
    line("new_ports_tracer", shape(Me, none, erlang:trace_info(new_ports, tracer))),
    N = open(),
    line("inherited_flags", erlang:trace_info(N, flags)),
    true = erlang:port_close(N),
    line("events_new", events(Me, N)),
    line("new_ports_off", erlang:trace(new_ports, false, [ports])),
    line("new_ports_flags_off", erlang:trace_info(new_ports, flags)),
    N2 = open(),
    line("flags_after_off", erlang:trace_info(N2, flags)),
    line("existing_ports", erlang:trace(existing_ports, true, [ports]) >= 1),
    line("existing_flags", erlang:trace_info(N2, flags)),
    line("existing_ports_off", erlang:trace(existing_ports, false, [ports]) >= 1),
    true = erlang:port_close(N2),
    line("events_after_off", events(Me, N2)),
    halt(0).
"#;

#[test]
fn port_trace_events_match_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let code_dir = tempdir("port-trace-events");
    erlc(
        &otp_root.join("bin").join("erlc"),
        &code_dir,
        &[("dream_port_trace_events", EVENTS_SRC)],
    );
    support::assert_erl_eval_matches_otp(
        "port trace events",
        &otp_root,
        &code_dir,
        &[],
        "dream_port_trace_events:main().",
        &[],
        12,
    );
}

const EDGES_SRC: &str = r#"-module(dream_port_trace_edges).
-export([main/0]).

line(Label, Value) -> io:format("~s -> ~0p~n", [Label, Value]).

shape(Me, Port, T) when is_tuple(T) ->
    list_to_tuple([shape(Me, Port, E) || E <- tuple_to_list(T)]);
shape(Me, _Port, Me) -> me;
shape(_Me, Port, Port) -> port;
shape(_Me, _Port, X) when is_pid(X) -> pid;
shape(_Me, _Port, X) when is_port(X) -> other_port;
shape(_Me, _Port, X) -> X.

events(Me, Port) ->
    Ref = erlang:trace_delivered(all),
    receive {trace_delivered, all, Ref} -> ok end,
    drain(Me, Port, []).
drain(Me, Port, Acc) ->
    receive
        T when element(1, T) =:= trace orelse element(1, T) =:= trace_ts,
               element(2, T) =:= Port ->
            drain(Me, Port, [T | Acc])
    after 0 -> lists:reverse(Acc)
    end.
shaped(Me, Port) -> [shape(Me, Port, T) || T <- events(Me, Port)].

open() -> open_port({spawn_executable, "/bin/cat"}, [binary, use_stdio]).
collect_data(P, Acc) ->
    receive {P, {data, D}} -> collect_data(P, <<Acc/binary, D/binary>>)
    after 300 -> Acc
    end.

%% The timestamp a trace_ts message ends with, reduced to its kind.
ts_kind({_, _, _} = Now) ->
    {Mega, S, Us} = Now,
    {now, is_integer(Mega) andalso Mega > 1000, S < 1000000, Us < 1000000};
ts_kind({Mono, Unique}) when is_integer(Mono), is_integer(Unique) ->
    {strict_monotonic, abs(erlang:monotonic_time(nanosecond) - Mono) < 10000000000};
ts_kind(Mono) when is_integer(Mono) ->
    {monotonic, abs(erlang:monotonic_time(nanosecond) - Mono) < 10000000000}.

main() ->
    Me = self(),
    %% port_control reports the request, then fails in the spawn driver;
    %% port_call has no driver callback and reports nothing.
    P = open(),
    1 = erlang:trace(P, true, [ports, send, 'receive', {tracer, Me}]),
    line("control", try erlang:port_control(P, 99, <<"x">>) catch C1:R1 -> {C1, R1} end),
    line("call", try erlang:port_call(P, 99, <<>>) catch C2:R2 -> {C2, R2} end),
    line("control_events", shaped(Me, P)),

    %% A session whose send pattern is off sees no port send event.
    line("send_off", erlang:trace_pattern(send, false, [])),
    true = port_command(P, <<"q">>),
    receive {P, {data, <<"q">>}} -> ok end,
    line("send_off_events", shaped(Me, P)),
    line("send_on", erlang:trace_pattern(send, true, [])),
    true = port_command(P, <<"r">>),
    receive {P, {data, <<"r">>}} -> ok end,
    line("send_on_events", shaped(Me, P)),
    true = erlang:port_close(P),
    _ = events(Me, P),

    %% Timestamps are real clock readings.
    TsKinds = [begin
        Q = open(),
        1 = erlang:trace(Q, true, [ports, Flag, {tracer, Me}]),
        true = erlang:port_close(Q),
        [{trace_ts, Q, closed, normal, Ts}] = events(Me, Q),
        ts_kind(Ts)
    end || Flag <- [timestamp, monotonic_timestamp, strict_monotonic_timestamp]],
    line("timestamps", TsKinds),

    %% A port can be another port's tracer.
    TP = open_port({spawn, "cat >/dev/null"}, [binary, out]),
    S = open(),
    line("port_tracer", erlang:trace(S, true, [ports, {tracer, TP}])),
    line("port_tracer_info", shape(Me, S, erlang:trace_info(S, tracer)) =:= {tracer, other_port}),
    line("port_tracer_flags", erlang:trace_info(S, flags)),
    true = erlang:port_close(S),
    true = erlang:port_close(TP),

    %% Inbound data for an owner that has exited is not traced.
    Parent = self(),
    Owner = spawn(fun() ->
        O = open_port({spawn, "sleep 0.3; echo hi"}, [binary]),
        true = unlink(O),
        1 = erlang:trace(O, true, [send, {tracer, Parent}]),
        Parent ! {port, O}
    end),
    O = receive {port, Port0} -> Port0 end,
    ORef = monitor(process, Owner),
    receive {'DOWN', ORef, _, _, _} -> ok end,
    timer:sleep(600),
    line("dead_owner_events", shaped(Me, O)),
    _ = (try erlang:port_close(O) catch error:badarg -> true end),

    %% The open event names the port by its bytes read as Latin-1.
    0 = erlang:trace(new_ports, true, [ports, {tracer, Me}]),
    N = open_port({spawn, "true caf" ++ [233]}, [binary]),
    0 = erlang:trace(new_ports, false, [ports]),
    line("open_name", [element(5, T) || T <- shaped(Me, N), element(3, T) =:= open]),
    %% A port that traces itself reports nothing: `erl_tracer` discards an event
    %% whose tracer is the tracee, so the echo is only the commands.
    Own = open(),
    1 = erlang:trace(Own, true, ['receive', send, {tracer, Own}]),
    [true = port_command(Own, <<"x">>) || _ <- lists:seq(1, 20)],
    line("self_traced", collect_data(Own, <<>>)),
    true = erlang:port_close(Own),
    halt(0).
"#;

#[test]
fn port_trace_edges_match_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let code_dir = tempdir("port-trace-edges");
    erlc(
        &otp_root.join("bin").join("erlc"),
        &code_dir,
        &[("dream_port_trace_edges", EDGES_SRC)],
    );
    support::assert_erl_eval_matches_otp(
        "port trace edges",
        &otp_root,
        &code_dir,
        &[],
        "dream_port_trace_edges:main().",
        &[],
        12,
    );
}
