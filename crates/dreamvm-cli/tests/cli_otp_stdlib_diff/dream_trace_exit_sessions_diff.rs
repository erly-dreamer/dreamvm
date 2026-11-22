//! Exit events follow each tracee's session registration order.

#[allow(unused_imports)]
use crate::support;

use support::{assert_result_lines_match, otp_root, run_dream_escript, run_otp_escript};

const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    First = trace:session_create(first_exit, self(), []),
    Second = trace:session_create(second_exit, self(), []),
    {Worker, Monitor} = spawn_monitor(fun() -> receive go -> exit(boom) end end),
    trace:process(First, Worker, true, [procs, timestamp]),
    trace:process(Second, Worker, true, [procs]),
    Worker ! go,
    receive {'DOWN', Monitor, process, Worker, boom} -> ok
    after 5000 -> halt(2)
    end,
    Ref = erlang:trace_delivered(Worker),
    receive {trace_delivered, Worker, Ref} -> ok
    after 5000 -> halt(3)
    end,
    io:format("events=~p~n", [drain(Worker, [])]),
    trace:session_destroy(Second),
    trace:session_destroy(First),
    halt(0).

drain(Worker, Acc) ->
    receive
        {trace, Worker, exit, boom} -> drain(Worker, [plain | Acc]);
        {trace_ts, Worker, exit, boom, _} -> drain(Worker, [timestamp | Acc])
    after 0 -> lists:reverse(Acc)
    end.
"#;

#[test]
fn exit_traces_follow_reverse_session_registration() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = support::executable_tempfile("trace-exit-sessions", ".escript", DRIVER);
    let otp = run_otp_escript(&otp_root, &script, &[]);
    let expected = probe_lines(&otp);
    assert_eq!(
        expected,
        ["events=[plain,timestamp]"],
        "OTP exit oracle changed: {otp}"
    );
    let dream = run_dream_escript(&otp_root, &script, &[]);
    let actual = probe_lines(&dream);
    assert_result_lines_match(&actual, &expected, &dream, "ordered exit sessions");
}

fn probe_lines(output: &str) -> Vec<String> {
    output
        .lines()
        .filter(|line| line.starts_with("events="))
        .map(str::to_owned)
        .collect()
}
