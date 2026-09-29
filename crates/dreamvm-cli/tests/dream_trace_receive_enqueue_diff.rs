//! Ordinary receive trace publication follows mailbox enqueue, including
//! messages a selective receive has not removed.

mod support;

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
    flush(Worker),
    io:format("before=~p~n", [drain([])]),
    Worker ! go,
    flush(Worker),
    io:format("after=~p~n", [drain([])]),
    trace:session_destroy(Session),
    halt(0).

flush(Worker) ->
    Ref = erlang:trace_delivered(Worker),
    receive {trace_delivered, Worker, Ref} -> ok after 5000 -> halt(2) end.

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
        ["before=[hold]", "after=[go]"],
        "OTP receive oracle changed: {otp}"
    );
    let dream = run_dream_escript(&otp_root, &script, &[]);
    let actual = result_lines(&dream);
    assert_result_lines_match(&actual, &expected, &dream, "receive trace enqueue");
}
