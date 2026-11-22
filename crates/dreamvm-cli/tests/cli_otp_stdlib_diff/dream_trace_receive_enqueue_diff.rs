//! Ordinary receive trace publication follows mailbox enqueue, including
//! messages a selective receive has not removed.

#[allow(unused_imports)]
use crate::support;

use support::{
    assert_result_lines_match, otp_root, result_lines, run_dream_escript, run_otp_escript,
};

const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Session = trace:session_create(receive_enqueue, self(), []),
    Worker = spawn(fun() -> receive go -> ok end end),
    trace:process(Session, Worker, true, ['receive']),
    Worker ! hold,
    Hold = receive_trace(Worker, hold),
    io:format("before|~p~n", [[Hold | drain([])]]),
    Worker ! go,
    Go = receive_trace(Worker, go),
    io:format("after|~p~n", [[Go | drain([])]]),
    trace:session_destroy(Session),
    halt(0).

%% trace_delivered flushes emitted events; it does not make Worker fetch
%% incoming signals. Observe the event itself before sending the matching go.
receive_trace(Worker, Expected) ->
    receive {trace, Worker, 'receive', Expected} -> Expected
    after 5000 -> halt(2)
    end.

drain(Acc) ->
    receive
        {trace, _, 'receive', Message} -> drain([Message | Acc])
    after 0 -> lists:reverse(Acc)
    end.
"#;

#[test]
fn receive_trace_precedes_selective_receive_removal() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = support::executable_tempfile("trace-receive-enqueue", ".escript", DRIVER);
    let otp = run_otp_escript(&otp_root, &script, &[]);
    let expected = result_lines(&otp);
    assert_eq!(
        expected,
        ["before|[hold]", "after|[go]"],
        "OTP receive oracle changed: {otp}"
    );
    let dream = run_dream_escript(&otp_root, &script, &[]);
    let actual = result_lines(&dream);
    assert_result_lines_match(&actual, &expected, &dream, "receive trace enqueue");
}

const MIXED_DESTINATIONS: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Port = (dbg:trace_port(ip, 0))(),
    <<0, PortNo:16>> = erlang:port_control(Port, $p, []),
    {ok, Socket} = gen_tcp:connect({127,0,0,1}, PortNo,
                                    [binary, {active, false}], 5000),
    ProcessSession = trace:session_create(process_receive, self(), []),
    PortSession = trace:session_create(port_receive, Port, []),
    Worker = spawn(fun() -> receive go -> ok end end),
    1 = trace:process(ProcessSession, Worker, true, ['receive']),
    1 = trace:process(PortSession, Worker, true, ['receive']),
    Worker ! hold,
    flush(Worker),
    First = {read_process(Worker), read_port(Socket, Worker)},
    Worker ! go,
    flush(Worker),
    Second = {read_process(Worker), read_port(Socket, Worker)},
    io:format("first|~p~nsecond|~p~n", [First, Second]),
    trace:session_destroy(PortSession),
    trace:session_destroy(ProcessSession),
    gen_tcp:close(Socket),
    port_close(Port),
    halt(0).

flush(Worker) ->
    Ref = erlang:trace_delivered(Worker),
    receive {trace_delivered, Worker, Ref} -> ok
    after 5000 -> erlang:error(delivery_timeout)
    end.

read_process(Worker) ->
    receive {trace, Worker, 'receive', Message} -> Message
    after 5000 -> erlang:error(process_trace_timeout)
    end.

read_port(Socket, Worker) ->
    {ok, <<0, Size:32>>} = gen_tcp:recv(Socket, 5, 5000),
    {ok, Binary} = gen_tcp:recv(Socket, Size, 5000),
    {trace, Worker, 'receive', Message} = binary_to_term(Binary),
    Message.
"#;

#[test]
fn receive_trace_reaches_process_and_ip_port_sessions_in_arrival_order() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = support::executable_tempfile(
        "trace-receive-mixed-destinations",
        ".escript",
        MIXED_DESTINATIONS,
    );
    let otp = run_otp_escript(&otp_root, &script, &[]);
    let expected = result_lines(&otp);
    assert_eq!(
        expected,
        ["first|{hold,hold}", "second|{go,go}"],
        "OTP mixed receive oracle changed: {otp}"
    );
    let dream = run_dream_escript(&otp_root, &script, &[]);
    let actual = result_lines(&dream);
    assert_result_lines_match(
        &actual,
        &expected,
        &dream,
        "mixed receive trace destinations",
    );
}
