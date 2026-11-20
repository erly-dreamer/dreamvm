//! Differential: scheduler binding, DREAM vs pinned OTP, on `+S 2:2`.
//!
//! `process_flag(scheduler, N)` (`bif.c`) and `{scheduler, N}` in `spawn_opt` and
//! `spawn_request` (`erts_parse_spawn_opts`, `erl_process.c`) accept a small integer
//! from 0 (unbound) to the number of schedulers. A bound child runs on that
//! scheduler, reports it through `erlang:system_info(scheduler_id)`, and does not run
//! while its scheduler is offline. `process_flag` returns the previous binding. A bad
//! option to `spawn_request` comes back asynchronously as `{Tag, Ref, error, badopt}`
//! unless `reply` suppresses errors.
//!
//! DREAM runs a process on the scheduler its pid names, so `process_flag(scheduler, N)`
//! for a running process records the binding without moving the process; the probe
//! does not observe where the caller runs afterwards.

mod support;

use support::{otp_root, tempdir};

use std::path::Path;
use std::process::Command;

const PROBE: &str = "dream_scheduler_binding_probe";

const PROBE_SRC: &str = r#"-module(dream_scheduler_binding_probe).
-export([main/0]).

line(Label, Value) -> io:format("~s -> ~0p~n", [Label, Value]).

attempt(Fun) ->
    try Fun() of
        Value -> {ok, Value}
    catch
        Class:Reason -> {Class, Reason}
    end.

report(Parent) ->
    Parent ! {entered, self(), erlang:system_info(scheduler_id), process_flag(scheduler, 0)},
    receive stop -> ok end.

entered(Pid) ->
    receive {entered, Pid, Home, Binding} -> {Home, Binding}
    after 2000 -> timeout
    end.

child(Opts) ->
    Self = self(),
    Pid = spawn_opt(fun() -> report(Self) end, Opts),
    Result = entered(Pid),
    Pid ! stop,
    Result.

main() ->
    line("schedulers", erlang:system_info(schedulers)),
    line("unbound_flag", process_flag(scheduler, 0)),
    line("bind_flag", [process_flag(scheduler, 1), process_flag(scheduler, 0)]),
    line("bad_flags", [attempt(fun() -> process_flag(scheduler, V) end) || V <- [-1, 3, 1.0, a]]),
    line("spawn_bound_2", child([{scheduler, 2}])),
    line("spawn_bound_1", child([{scheduler, 1}])),
    line("spawn_unbound", case child([{scheduler, 0}]) of {H, 0} when H >= 1, H =< 2 -> unbound; O -> O end),
    line("spawn_bad", [attempt(fun() -> spawn_opt(fun() -> ok end, [{scheduler, V}]) end) || V <- [-1, 3, 1.0]]),
    Self = self(),
    Ref = spawn_request(fun() -> report(Self) end, [{scheduler, 2}]),
    line("request_bound", receive {spawn_reply, Ref, ok, P} -> Res = entered(P), P ! stop, Res after 2000 -> timeout end),
    line("request_bad", [begin
                             R = spawn_request(fun() -> ok end, [{scheduler, V}]),
                             receive {spawn_reply, R, K, X} -> {K, X} after 1000 -> timeout end
                         end || V <- [-1, 3, 1.0]]),
    Mode = fun(Opts) ->
                   R = spawn_request(fun() -> ok end, Opts),
                   receive {T, R, K, X} -> {T, K, X} after 300 -> none end
           end,
    line("badopt_reply_modes", [Mode(O) || O <- [[{bogus, 1}, {reply, no}],
                                                 [{reply, success_only}, {bogus, 1}],
                                                 [{reply_tag, t}, {bogus, 1}],
                                                 [{bogus, 1}, {reply_tag, t}],
                                                 [{reply, error_only}, {bogus, 1}]]]),
    line("offline", erlang:system_flag(schedulers_online, 1)),
    Parked = spawn_opt(fun() -> report(Self) end, [{scheduler, 2}]),
    timer:sleep(200),
    line("parked_reductions", process_info(Parked, reductions)),
    line("parked_entered", receive {entered, Parked, _, _} -> ran after 0 -> waiting end),
    line("online", erlang:system_flag(schedulers_online, 2)),
    line("resumed", entered(Parked)),
    Parked ! stop,
    halt(0).
"#;

fn run(binary: &Path, dream: bool, otp_root: &Path, dir: &Path) -> String {
    let mut command = Command::new(binary);
    if dream {
        command.arg("erl");
    }
    let output = command
        .args(["+S", "2:2", "-noshell", "-pa"])
        .arg(dir)
        .args(["-eval", "dream_scheduler_binding_probe:main()."])
        .env("DREAM_OTP_ROOT", otp_root)
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off")
        .output()
        .expect("run scheduler binding probe");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    assert!(
        output.status.success(),
        "scheduler binding probe failed:\n{text}"
    );
    text
}

#[test]
fn scheduler_binding_matches_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("scheduler-binding");
    support::erlc(
        &otp_root.join("bin").join("erlc"),
        &dir,
        &[(PROBE, PROBE_SRC)],
    );

    let oracle = run(&otp_root.join("bin").join("erl"), false, &otp_root, &dir);
    let oracle_verdicts = support::verdicts(&oracle, " -> ");
    for expected in [
        "bind_flag -> [0,1]",
        "spawn_bound_2 -> {2,2}",
        "request_bad -> [{error,badopt},{error,badopt},{error,badopt}]",
        "parked_reductions -> {reductions,0}",
        "parked_entered -> waiting",
        "resumed -> {2,2}",
    ] {
        assert!(
            oracle_verdicts.contains(expected),
            "OTP scheduler binding oracle drifted: expected {expected:?}\nOTP said:\n{oracle_verdicts}",
        );
    }

    let dream = run(&support::dream_bin(), true, &otp_root, &dir);
    assert_eq!(
        support::verdicts(&dream, " -> "),
        oracle_verdicts,
        "scheduler binding must match OTP\n=== DREAM ===\n{dream}\n=== ORACLE ===\n{oracle}",
    );
}
