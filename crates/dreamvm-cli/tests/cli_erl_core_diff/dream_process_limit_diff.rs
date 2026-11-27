//! Differential: the `+P` process limit, DREAM vs pinned OTP.
//!
//! OTP validates `+P` in `erl_init.c`, rounds the table up to a power of two in
//! `erts_ptab_init_table`, and reports it through `erts_ptab_max`. When
//! `alloc_process` finds the table full, `erl_create_process` logs
//! `Too many processes` through `erts_send_error_to_logger_str` and fails the
//! spawn with `system_limit`: an exception for the synchronous spawn BIFs and an
//! `{Tag, Ref, error, system_limit}` reply for `spawn_request`. No link or monitor
//! is created, and the VM keeps running.
//!
//! The probe fills the table from the `-eval` process and records every spawn
//! variant at the limit, then releases the parked processes and spawns again.
//! Boot process counts differ between the VMs, so the probe reports only
//! comparisons against its own baseline.

#[allow(unused_imports)]
use crate::support;

use support::{otp_root, tempdir};

use std::path::Path;
use std::process::{Command, Output};

const PROBE: &str = "dream_process_limit_probe";

const PROBE_SRC: &str = r#"-module(dream_process_limit_probe).
-export([main/0, limit/0, park/0]).

park() -> receive stop -> ok end.

attempt(Fun) ->
    try Fun() of
        Value -> {ok, shape(Value)}
    catch
        Class:Reason -> {Class, Reason}
    end.

shape(Pid) when is_pid(Pid) -> pid;
shape({Pid, Ref}) when is_pid(Pid), is_reference(Ref) -> pid_ref;
shape(Other) -> Other.

fill(Parked) ->
    try spawn(fun park/0) of
        Pid -> fill([Pid | Parked])
    catch
        Class:Reason -> {{Class, Reason}, Parked}
    end.

reply(Ref) ->
    receive
        {Tag, Ref, Kind, Result} -> {Tag, Kind, Result}
    after 500 -> no_reply
    end.

request(Opts) ->
    fun() -> reply(spawn_request(fun park/0, Opts)) end.

settle(Baseline, 0) -> erlang:system_info(process_count) =:= Baseline;
settle(Baseline, Tries) ->
    case erlang:system_info(process_count) of
        Baseline -> true;
        _ -> timer:sleep(10), settle(Baseline, Tries - 1)
    end.

line(Label, Value) -> io:format("~s -> ~0p~n", [Label, Value]).

limit() ->
    line("process_limit", erlang:system_info(process_limit)),
    halt(0).

main() ->
    Before = process_info(self(), [links, monitors]),
    Baseline = erlang:system_info(process_count),
    Limit = erlang:system_info(process_limit),
    line("process_limit", Limit),
    {Failure, Parked} = fill([]),
    line("fill", Failure),
    line("count_is_limit", erlang:system_info(process_count) =:= Limit),
    line("spawn/1", attempt(fun() -> spawn(fun park/0) end)),
    line("spawn/3", attempt(fun() -> spawn(?MODULE, park, []) end)),
    line("spawn/2", attempt(fun() -> spawn(node(), fun park/0) end)),
    line("spawn_link/1", attempt(fun() -> spawn_link(fun park/0) end)),
    line("spawn_link/3", attempt(fun() -> spawn_link(?MODULE, park, []) end)),
    line("spawn_monitor/1", attempt(fun() -> spawn_monitor(fun park/0) end)),
    line("spawn_monitor/3", attempt(fun() -> spawn_monitor(?MODULE, park, []) end)),
    line("spawn_opt/2", attempt(fun() -> spawn_opt(fun park/0, [link, monitor]) end)),
    line("spawn_opt/4", attempt(fun() -> spawn_opt(?MODULE, park, [], [link]) end)),
    line("spawn_request", attempt(request([]))),
    line("spawn_request_error_only", attempt(request([{reply_tag, tag}, {reply, error_only}]))),
    line("spawn_request_success_only", attempt(request([{reply, success_only}]))),
    line("spawn_request_no_reply", attempt(request([{reply, no}]))),
    line("spawn_request_monitor", attempt(request([monitor, link]))),
    line("caller_unchanged", process_info(self(), [links, monitors]) =:= Before),
    [Pid ! stop || Pid <- Parked],
    line("count_recovers", settle(Baseline, 500)),
    line("spawn_after_recovery", attempt(fun() -> spawn(fun park/0) end)),
    halt(0).
"#;

fn command(
    binary: &Path,
    dream: bool,
    otp_root: &Path,
    dir: &Path,
    flags: &[&str],
    eval: &str,
) -> Command {
    let mut command = Command::new(binary);
    if dream {
        command.arg("erl");
    }
    command
        .args(flags)
        .args(["-noshell", "-pa"])
        .arg(dir)
        .args(["-eval", eval])
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off");
    command
}

fn run(mut command: Command) -> (Output, String) {
    let output = command.output().expect("run process-limit probe");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    (output, text)
}

fn too_many_processes_reports(text: &str) -> usize {
    text.lines()
        .filter(|line| line.trim() == "Too many processes")
        .count()
}

#[test]
fn spawning_past_the_process_limit_matches_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("process-limit");
    support::erlc(
        &otp_root.join("bin").join("erlc"),
        &dir,
        &[(PROBE, PROBE_SRC)],
    );
    let eval = "dream_process_limit_probe:main().";
    let flags = ["+P", "1024"];

    let (oracle_out, oracle) = run(command(
        &otp_root.join("bin").join("erl"),
        false,
        &otp_root,
        &dir,
        &flags,
        eval,
    ));
    assert!(oracle_out.status.success(), "OTP probe failed:\n{oracle}");
    let oracle_verdicts = support::verdicts(&oracle, " -> ");
    for expected in [
        "process_limit -> 1024",
        "fill -> {error,system_limit}",
        "count_is_limit -> true",
        "spawn/1 -> {error,system_limit}",
        "spawn_opt/2 -> {error,system_limit}",
        "spawn_request -> {ok,{spawn_reply,error,system_limit}}",
        "spawn_request_error_only -> {ok,{tag,error,system_limit}}",
        "spawn_request_success_only -> {ok,no_reply}",
        "caller_unchanged -> true",
        "count_recovers -> true",
        "spawn_after_recovery -> {ok,pid}",
    ] {
        assert!(
            oracle_verdicts.contains(expected),
            "OTP process-limit oracle drifted: expected {expected:?}\nOTP said:\n{oracle_verdicts}",
        );
    }
    let oracle_reports = too_many_processes_reports(&oracle);
    assert_eq!(
        oracle_reports, 15,
        "OTP logs one `Too many processes` report per refused spawn\n{oracle}"
    );

    let (dream_out, dream) = run(command(
        &support::dream_bin(),
        true,
        &otp_root,
        &dir,
        &flags,
        eval,
    ));
    assert!(dream_out.status.success(), "DREAM probe failed:\n{dream}");
    assert_eq!(
        support::verdicts(&dream, " -> "),
        oracle_verdicts,
        "spawn failures at the process limit must match OTP\n=== DREAM ===\n{dream}\n=== ORACLE ===\n{oracle}",
    );
    assert_eq!(
        too_many_processes_reports(&dream),
        oracle_reports,
        "each refused spawn must log `Too many processes` like OTP\n{dream}"
    );
}

#[test]
fn process_limit_flag_rounding_matches_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("process-limit-flag");
    support::erlc(
        &otp_root.join("bin").join("erlc"),
        &dir,
        &[(PROBE, PROBE_SRC)],
    );
    let eval = "dream_process_limit_probe:limit().";
    for (requested, reported) in [
        (None, "1048576"),
        (Some("1025"), "2048"),
        (Some("3000"), "4096"),
        (Some("134217727"), "134217727"),
    ] {
        let flags: Vec<&str> = requested.map_or_else(Vec::new, |n| vec!["+P", n]);
        let expected = format!("process_limit -> {reported}");
        let (_, oracle) = run(command(
            &otp_root.join("bin").join("erl"),
            false,
            &otp_root,
            &dir,
            &flags,
            eval,
        ));
        assert_eq!(
            support::verdicts(&oracle, " -> "),
            expected,
            "OTP drifted for {flags:?}"
        );
        let (_, dream) = run(command(
            &support::dream_bin(),
            true,
            &otp_root,
            &dir,
            &flags,
            eval,
        ));
        assert_eq!(
            support::verdicts(&dream, " -> "),
            expected,
            "DREAM for {flags:?}:\n{dream}"
        );
    }
    for invalid in ["1023", "134217728"] {
        let flags = ["+P", invalid];
        let (oracle, oracle_text) = run(command(
            &otp_root.join("bin").join("erl"),
            false,
            &otp_root,
            &dir,
            &flags,
            eval,
        ));
        assert!(
            !oracle.status.success()
                && oracle_text.contains(&format!("bad number of processes {invalid}")),
            "OTP rejects +P {invalid}:\n{oracle_text}"
        );
        let (dream, dream_text) = run(command(
            &support::dream_bin(),
            true,
            &otp_root,
            &dir,
            &flags,
            eval,
        ));
        assert!(
            dream.status.code() == oracle.status.code() && !dream_text.contains("process_limit ->"),
            "DREAM must refuse to start with +P {invalid} with erl's exit status:\n{dream_text}"
        );
    }
}
