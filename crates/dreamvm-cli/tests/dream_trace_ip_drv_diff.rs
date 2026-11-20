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
//! Delivering trace messages to a tracer port is covered separately.

mod support;

use support::{erlc, otp_root, tempdir};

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
