//! OTP's built-in `erl_tracer` module forwards a local Port State through
//! the same trace session order as a process tracer. The IP port exercises
//! the Module callback route for receive, send, call, and exception_from.

mod support;

use support::{
    assert_result_lines_match, otp_root, result_lines, run_dream_escript, run_otp_escript,
};

const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
-export([worker/0, boom/1]).

main(_) ->
    Port = (dbg:trace_port(ip, 0))(),
    <<0, PortNo:16>> = erlang:port_control(Port, $p, []),
    {ok, Socket} = gen_tcp:connect({127,0,0,1}, PortNo,
                                    [binary, {active, false}], 5000),
    ProcessSession = trace:session_create(process_destination, self(), []),
    ModuleSession = trace:session_create(module_port_destination,
                                         {erl_tracer, Port}, []),
    Worker = spawn(?MODULE, worker, []),
    Flags = [send, 'receive', call],
    1 = trace:process(ProcessSession, Worker, true, Flags),
    1 = trace:process(ModuleSession, Worker, true, Flags),
    MatchSpec = [{'_', [], [{exception_trace}]}],
    1 = trace:function(ProcessSession, {?MODULE, boom, 1}, MatchSpec, [local]),
    1 = trace:function(ModuleSession, {?MODULE, boom, 1}, MatchSpec, [local]),
    Worker ! {go, self()},
    receive {done, Worker} -> ok after 5000 -> erlang:error(worker_timeout) end,
    Ref = erlang:trace_delivered(Worker),
    receive {trace_delivered, Worker, Ref} -> ok
    after 5000 -> erlang:error(delivery_timeout)
    end,
    ProcessEvents = [read_process(Worker) || _ <- lists:seq(1, 5)],
    PortEvents = [read_port(Socket, Worker) || _ <- lists:seq(1, 5)],
    io:format("process=~0p port=~0p~n", [ProcessEvents, PortEvents]),
    Worker ! stop,
    trace:session_destroy(ModuleSession),
    trace:session_destroy(ProcessSession),
    gen_tcp:close(Socket),
    port_close(Port),
    halt(0).

worker() ->
    receive {go, Parent} ->
        Parent ! ready,
        try boom(1) catch error:boom -> ok end,
        Parent ! {done, self()},
        receive stop -> ok end
    end.

boom(_) -> erlang:error(boom).

read_process(Worker) ->
    receive
        Event = {trace, Worker, _, _} -> event(Event);
        Event = {trace, Worker, _, _, _} -> event(Event)
    after 5000 -> erlang:error(process_trace_timeout)
    end.

read_port(Socket, Worker) ->
    {ok, <<0, Size:32>>} = gen_tcp:recv(Socket, 5, 5000),
    {ok, Binary} = gen_tcp:recv(Socket, Size, 5000),
    Event = binary_to_term(Binary),
    Worker = element(2, Event),
    event(Event).

event({trace, _, 'receive', {go, _}}) -> 'receive';
event({trace, _, send, ready, _}) -> send;
event({trace, _, call, {_, boom, [1]}}) -> call;
event({trace, _, exception_from, {_, boom, 1}, {error, boom}}) -> exception_from;
event({trace, _, send, {done, _}, _}) -> done_send;
event(Other) -> {unexpected, Other}.
"#;

#[test]
fn builtin_module_port_state_matches_process_session_for_each_event_class() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = support::executable_tempfile("trace-builtin-module", ".escript", DRIVER);
    let otp = run_otp_escript(&otp_root, &script, &[]);
    let expected = result_lines(&otp);
    assert_eq!(
        expected,
        ["process=['receive',send,call,exception_from,done_send] \
          port=['receive',send,call,exception_from,done_send]"],
        "OTP built-in module oracle changed: {otp}"
    );
    let dream = run_dream_escript(&otp_root, &script, &[]);
    let actual = result_lines(&dream);
    assert_result_lines_match(&actual, &expected, &dream, "built-in module port tracer");
}
