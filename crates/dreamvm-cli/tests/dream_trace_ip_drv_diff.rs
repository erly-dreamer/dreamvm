//! Differential: the linked-in `trace_ip_drv` driver, DREAM vs pinned OTP 29.
//!
//! `dbg:trace_port(ip, Port)` opens `{spawn, "trace_ip_drv <Port> <Queue> <Flags>"}`
//! (`lib/runtime_tools/c_src/trace_ip_drv.c`): a TCP listener that forwards each
//! message written to the port to one connected client as
//! `<<Op:8, Size:32, Term/binary>>`, with `Op` 1 reporting dropped messages.
//! The probe drives the driver by hand over `port_command/2`, so the framing is
//! compared without any tracing: start-argument errors, the listen port from
//! `port_control(Port, $p, [])`, queueing before a client connects, the
//! bounded queue's drop frame, a second client being refused, and `port_info`
//! names.
//!
//! The pinned OTP loads the driver with `erl_ddll`; DREAM links it in, so the
//! probe ignores a failed `erl_ddll:load_driver/2` exactly as `dbg` does.
//!
//! The last two tests send real trace messages through the driver, with
//! `erlang:trace/3` and with `dbg:tracer(port, dbg:trace_port(ip, 0))`, and
//! decode the frames a TCP client receives. They are known-red: see their docs.

mod support;

use support::{erlc, otp_root, tempdir};

const TRACER_PROBE_SRC: &str = r#"-module(tracer_port).
-export([main/0, dbg_main/0, worker/0]).

line(Label, Value) -> io:format("~s -> ~0p~n", [Label, Value]).

shape(Worker, T) when is_tuple(T) -> list_to_tuple([shape(Worker, E) || E <- tuple_to_list(T)]);
shape(Worker, L) when is_list(L) -> [shape(Worker, E) || E <- L];
shape(Worker, Worker) -> worker;
shape(_, P) when is_pid(P) -> pid;
shape(_, P) when is_port(P) -> port;
shape(_, R) when is_reference(R) -> ref;
shape(_, X) -> X.

worker() ->
    receive
        {ping, From} -> From ! pong, worker();
        {spawn_child, From} ->
            Child = spawn(fun() -> ok end),
            From ! {child, Child},
            worker();
        stop -> ok
    end.

frames(<<>>) -> [];
frames(<<0, Size:32, Rest/binary>>) ->
    <<Data:Size/binary, Tail/binary>> = Rest,
    [binary_to_term(Data) | frames(Tail)];
frames(<<1, Count:32, Tail/binary>>) -> [{dropped, Count} | frames(Tail)].

drain(S, Acc) ->
    case gen_tcp:recv(S, 0, 600) of
        {ok, B} -> drain(S, <<Acc/binary, B/binary>>);
        {error, _} -> Acc
    end.

load() ->
    Dir1 = filename:join(code:priv_dir(runtime_tools), "lib"),
    case catch erl_ddll:load_driver(Dir1, "trace_ip_drv") of
        ok -> ok;
        _ ->
            Arch = erlang:system_info(system_architecture),
            _ = catch erl_ddll:load_driver(filename:join(Dir1, Arch), "trace_ip_drv"),
            ok
    end.

main() ->
    load(),
    P = open_port({spawn, "trace_ip_drv 0 200 2"}, [eof]),
    <<0, Port:16>> = erlang:port_control(P, $p, []),
    {ok, S} = gen_tcp:connect({127,0,0,1}, Port, [binary, {active, false}]),
    timer:sleep(150),
    Worker = spawn(fun worker/0),
    line("trace", erlang:trace(Worker, true, [send, 'receive', procs, {tracer, P}])),
    timer:sleep(100),
    line("tracer_info", shape(Worker, erlang:trace_info(Worker, tracer))),
    Worker ! {ping, self()},
    receive pong -> ok end,
    Worker ! {spawn_child, self()},
    receive {child, _} -> ok end,
    Worker ! stop,
    timer:sleep(200),
    Events = [shape(Worker, E) || E <- frames(drain(S, <<>>))],
    line("events", Events),
    erlang:port_close(P),
    halt(0).

dbg_main() ->
    {ok, _} = dbg:tracer(port, dbg:trace_port(ip, 0)),
    {ok, LPort} = dbg:trace_port_control(get_listen_port),
    line("listen_port_valid", LPort > 0),
    {ok, S} = gen_tcp:connect({127,0,0,1}, LPort, [binary, {active, false}]),
    timer:sleep(150),
    Worker = spawn(fun worker/0),
    {ok, _} = dbg:p(Worker, [send, 'receive']),
    Worker ! {ping, self()},
    receive pong -> ok end,
    Worker ! stop,
    timer:sleep(200),
    line("events", [shape(Worker, E) || E <- frames(drain(S, <<>>))]),
    line("flush", dbg:flush_trace_port()),
    dbg:stop(),
    halt(0).
"#;

const PROBE_SRC: &str = r#"-module(dream_trace_ip_probe).
-export([main/0]).

line(Label, Value) -> io:format("~s -> ~0p~n", [Label, Value]).

guarded(Fun) ->
    try Fun() catch Class:Reason -> {Class, Reason} end.

%% `dbg:trace_port(ip, _)` loads the driver this way; a runtime that links the
%% driver in has no `erl_ddll`, and the failure is ignored.
load() ->
    Dir1 = filename:join(code:priv_dir(runtime_tools), "lib"),
    case catch erl_ddll:load_driver(Dir1, "trace_ip_drv") of
        ok -> ok;
        _ ->
            Arch = erlang:system_info(system_architecture),
            _ = catch erl_ddll:load_driver(filename:join(Dir1, Arch), "trace_ip_drv"),
            ok
    end.

listen_port(Port) ->
    <<0, N:16>> = erlang:port_control(Port, $p, []),
    N.

connect(Port) ->
    {ok, S} = gen_tcp:connect({127, 0, 0, 1}, listen_port(Port), [binary, {active, false}]),
    timer:sleep(150),
    S.

drain(S) ->
    case gen_tcp:recv(S, 0, 400) of
        {ok, Bin} -> [Bin | drain(S)];
        {error, _} -> []
    end.

frames(<<>>) -> [];
frames(<<Op, Size:32, Rest/binary>>) when Op =:= 0 ->
    <<Data:Size/binary, Tail/binary>> = Rest,
    [{binary, Data} | frames(Tail)];
frames(<<1, Count:32, Tail/binary>>) -> [{dropped, Count} | frames(Tail)].

main() ->
    load(),
    %% Port numbers and queue arguments.
    P = open_port({spawn, "trace_ip_drv 0 10 2"}, [eof]),
    line("name", erlang:port_info(P, name)),
    line("listen_port_valid", listen_port(P) > 0),
    line("control_other", guarded(fun() -> erlang:port_control(P, $x, []) end)),
    Busy = "trace_ip_drv " ++ integer_to_list(listen_port(P)) ++ " 10 2",
    line("port_in_use", guarded(fun() -> open_port({spawn, Busy}, [eof]) end)),
    line("non_numeric", guarded(fun() -> open_port({spawn, "trace_ip_drv x y z"}, [eof]) end)),
    line("too_few", guarded(fun() -> open_port({spawn, "trace_ip_drv 0 10"}, [eof]) end)),
    line("flags_too_big", guarded(fun() -> open_port({spawn, "trace_ip_drv 0 10 9"}, [eof]) end)),
    line("negative_queue", guarded(fun() -> open_port({spawn, "trace_ip_drv 0 -1 0"}, [eof]) end)),
    line("negative_flags", guarded(fun() -> open_port({spawn, "trace_ip_drv 0 10 -1"}, [eof]) end)),
    %% Fill-always: messages written before any client connects are queued.
    ok = lists:foreach(fun(M) -> true = erlang:port_command(P, M) end,
                       [<<"queued1">>, <<"queued2">>]),
    S = connect(P),
    true = erlang:port_command(P, <<"live3">>),
    true = erlang:port_command(P, <<>>),
    true = erlang:port_command(P, [<<"io">>, "list", [$!]]),
    line("frames_fill_always", frames(iolist_to_binary(drain(S)))),
    line("command_not_iodata", guarded(fun() -> erlang:port_command(P, atom) end)),
    true = gen_tcp:close(S) =:= ok,
    line("close", erlang:port_close(P)),
    %% No fill-always: messages before the client connects are dropped.
    Q = open_port({spawn, "trace_ip_drv 0 10 0"}, [eof]),
    true = erlang:port_command(Q, <<"lost">>),
    S2 = connect(Q),
    true = erlang:port_command(Q, <<"kept">>),
    line("frames_no_fill", frames(iolist_to_binary(drain(S2)))),
    %% A second client is accepted and dropped while the first is connected.
    {ok, Extra} = gen_tcp:connect({127, 0, 0, 1}, listen_port(Q), [binary, {active, false}]),
    timer:sleep(150),
    line("second_client", gen_tcp:recv(Extra, 0, 300)),
    gen_tcp:close(Extra),
    true = erlang:port_command(Q, <<"still_first">>),
    line("first_client_still_served", frames(iolist_to_binary(drain(S2)))),
    gen_tcp:close(S2),
    erlang:port_close(Q),
    %% A bounded queue collapses the overflow into one drop frame.
    D = open_port({spawn, "trace_ip_drv 0 3 2"}, [eof]),
    [true = erlang:port_command(D, <<N>>) || N <- lists:seq(1, 10)],
    S3 = connect(D),
    line("frames_dropped", frames(iolist_to_binary(drain(S3)))),
    gen_tcp:close(S3),
    erlang:port_close(D),
    halt(0).
"#;

#[test]
fn trace_ip_driver_framing_matches_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let code_dir = tempdir("trace-ip-drv");
    erlc(
        &otp_root.join("bin").join("erlc"),
        &code_dir,
        &[("dream_trace_ip_probe", PROBE_SRC)],
    );
    support::assert_erl_eval_matches_otp(
        "trace_ip_drv",
        &otp_root,
        &code_dir,
        &[],
        "dream_trace_ip_probe:main().",
        &[],
        15,
    );
}

fn compare_tracer(label: &str, entry: &str) {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let code_dir = tempdir("trace-ip-tracer");
    erlc(
        &otp_root.join("bin").join("erlc"),
        &code_dir,
        &[("tracer_port", TRACER_PROBE_SRC)],
    );
    support::assert_erl_eval_matches_otp(
        label,
        &otp_root,
        &code_dir,
        &[],
        &format!("tracer_port:{entry}()."),
        &[],
        2,
    );
}

/// KNOWN-RED: `erlang:trace(Pid, true, [send, 'receive', procs, {tracer, Port}])`
/// emits no trace messages on the core runtime. The tracer port itself is
/// recorded only for the calling process, and process tracing of another or
/// of the calling process produces no `send` or `receive` events even with a
/// pid tracer (`erlang:trace(self(), true, [send, {tracer, Pid}])` then
/// `self() ! x` delivers nothing), so no frame reaches the driver. Owner:
/// process tracing in `dreamvm-core-exec`. Writing a trace message to a tracer
/// port (`KernelTurnEvent::TraceDeliver` with a port tracer) is wired and
/// waits on that.
#[test]
#[ignore = "KNOWN-RED: erlang:trace/3 emits no send/receive/procs events, so a tracer port receives nothing"]
fn trace_messages_reach_a_tracer_port_like_pinned_otp() {
    compare_tracer("tracer port", "main");
}

/// KNOWN-RED: `dbg:tracer(port, Fun)` calls `trace:session_create/3`, which is
/// undefined on the core runtime (trace sessions are not implemented), so the
/// dbg server crashes before it opens the driver's client side. Owner: trace
/// sessions in `dreamvm-core-exec`, and the process tracing above.
#[test]
#[ignore = "KNOWN-RED: trace:session_create/3 is undefined, so dbg:tracer(port, _) crashes"]
fn dbg_ip_trace_round_trip_matches_pinned_otp() {
    compare_tracer("dbg ip round trip", "dbg_main");
}
