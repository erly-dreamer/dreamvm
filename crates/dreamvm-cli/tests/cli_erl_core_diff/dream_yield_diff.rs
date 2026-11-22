//! `erlang:yield/0` returns `true` and schedules the caller out. OTP's loader turns the
//! call into the `i_yield` instruction (`ops.tab`); the `erlang.beam` body only calls
//! `erlang:yield()` again. A process waiting in a yield loop must let the processes it
//! waits for run, with one scheduler or several.

#[allow(unused_imports)]
use crate::support;

use support::{otp_root, run_dream_escript, run_otp_escript, tempdir};

fn probe(schedulers: u32) -> String {
    format!(
        r#"#!/usr/bin/env escript
%%! -noshell +S {schedulers}
main(_) ->
    Self = self(),
    spawn(fun() -> Self ! {{plain, erlang:yield()}} end),
    io:format("plain=~p~n", [receive {{plain, R}} -> R after 3000 -> timeout end]),
    io:format("apply=~p~n", [apply(erlang, yield, [])]),
    F = fun erlang:yield/0,
    io:format("fun=~p~n", [F()]),
    T = ets:new(t, [public]),
    spawn(fun() -> ets:insert(T, {{done, true}}) end),
    io:format("loop=~p~n", [wait(T, 0)]),
    Waiters = [spawn_monitor(fun() -> exit(wait(T, 0)) end) || _ <- lists:seq(1, 8)],
    io:format("waiters=~p~n", [[receive {{'DOWN', R, process, P, Why}} -> Why after 3000 -> timeout end
                                || {{P, R}} <- Waiters]]).

wait(T, N) when N < 10000000 ->
    case ets:lookup(T, done) of
        [] -> erlang:yield(), wait(T, N + 1);
        _ -> done
    end;
wait(_, _) -> gave_up.
"#
    )
}

/// With one scheduler, a process spawned before a yield runs before the yielder resumes.
const ORDER_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell +S 1
main(_) ->
    Self = self(),
    spawn(fun() -> Self ! sibling_ran end),
    erlang:yield(),
    io:format("after_one_yield=~p~n", [receive sibling_ran -> got after 0 -> empty end]).
"#;

fn result_lines(output: &str) -> Vec<&str> {
    output.lines().filter(|line| line.contains('=')).collect()
}

fn assert_probe_matches(otp_root: &std::path::Path, label: &str, source: &str, expected: &[&str]) {
    let dir = tempdir(label);
    let script = dir.join("probe.escript");
    std::fs::write(&script, source).expect("write yield probe");
    let otp = run_otp_escript(otp_root, &script, &[]);
    assert_eq!(
        result_lines(&otp),
        expected,
        "pinned OTP oracle drifted: {otp}"
    );
    let dream = run_dream_escript(otp_root, &script, &[]);
    assert_eq!(result_lines(&dream), expected, "{label} differs: {dream}");
}

const EXPECTED: [&str; 5] = [
    "plain=true",
    "apply=true",
    "fun=true",
    "loop=done",
    "waiters=[done,done,done,done,done,done,done,done]",
];

#[test]
fn dream_yield_returns_and_lets_waited_processes_run_like_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    assert_probe_matches(&otp_root, "yield-s1", &probe(1), &EXPECTED);
    assert_probe_matches(&otp_root, "yield-s4", &probe(4), &EXPECTED);
    assert_probe_matches(
        &otp_root,
        "yield-order",
        ORDER_PROBE,
        &["after_one_yield=got"],
    );
}
