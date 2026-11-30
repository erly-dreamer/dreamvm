//! Differential: where a hibernating process is, and whether it wakes, DREAM vs
//! the pinned OTP 29.
//!
//! The two hibernate calls report differently in `process_info/2`:
//!
//! - `erlang:hibernate/3` (and `proc_lib:hibernate/3`, which calls it) discards
//!   the stack. Until the process wakes in its resume function, OTP reports it
//!   in `{erlang, hibernate, 3}` with an empty `current_stacktrace` and the
//!   location `{erlang, hibernate, 3, []}`.
//! - `erlang:hibernate/0` keeps the stack: the process is in the function that
//!   called it. A direct call is an instruction, and OTP's loader turns a tail
//!   call of it into "hibernate, then (deallocate,) return"
//!   (`erts/emulator/beam/emu/ops.tab`), so the caller's frame is still there
//!   while it waits and a process whose last call it is stays alive. A
//!   hibernated `gen_server` waits in `gen_server:loop_hibernate/4` this way.
//! - Applied (`erlang:apply/3`) or spawned (`spawn(erlang, hibernate, [])`,
//!   `spawn(fun erlang:hibernate/0)`), `erlang:hibernate/0` runs its Erlang
//!   fallback in `erlang.erl`, so the process waits inside
//!   `{erlang, hibernate, 0}`.

#[allow(unused_imports)]
use crate::support;

use std::process::Command;
use std::time::Duration;
use support::tempdir;

const PROBE: &str = r#"-module(dream_hibernate_location_probe).
-behaviour(gen_server).
-export([main/0, resume/2, tail_only/0, tail_last/1,
         init/1, handle_call/3, handle_cast/2]).
-compile({no_inline, [id/1]}).

id(X) -> X.

init(S) -> {ok, S}.
handle_call(hibernate, _, S) -> {reply, ok, S, hibernate};
handle_call(ping, _, S) -> {reply, pong, S}.
handle_cast(_, S) -> {noreply, S}.

%% The resume function of erlang:hibernate/3 and proc_lib:hibernate/3.
resume(Parent, Tag) -> receive M -> Parent ! {Tag, M} end.

%% `call_ext_only erlang:hibernate/0`: nothing is left to return to.
tail_only() -> erlang:hibernate().

%% `call_ext_last erlang:hibernate/0`: the frame goes only after the wait.
tail_last(Parent) ->
    Ref = id(make_ref()),
    Parent ! {ref, Ref},
    erlang:hibernate().

parked(Tag, P) ->
    receive after 200 -> ok end,
    Info = erlang:process_info(P, [status, current_function, current_location,
                                   current_stacktrace]),
    io:format("~s -> ~w~n", [Tag, Info]).

woken(Tag, Pattern) ->
    receive {Pattern, R} -> io:format("~s_wake -> ~w~n", [Tag, R])
    after 5000 -> io:format("~s_wake -> none~n", [Tag])
    end.

exited(Tag, P) ->
    Mon = erlang:monitor(process, P),
    P ! wake,
    receive {'DOWN', Mon, process, P, R} -> io:format("~s_exit -> ~w~n", [Tag, R])
    after 5000 -> io:format("~s_exit -> no_down~n", [Tag])
    end.

main() ->
    Self = self(),
    {ok, G} = gen_server:start(?MODULE, s, []),
    ok = gen_server:call(G, hibernate),
    parked("gen_server", G),
    io:format("gen_server_wake -> ~w~n", [gen_server:call(G, ping)]),

    P3 = spawn(fun() -> erlang:hibernate(?MODULE, resume, [Self, hibernate_3]) end),
    parked("hibernate_3", P3),
    P3 ! hello,
    woken("hibernate_3", hibernate_3),

    PL = spawn(fun() -> proc_lib:hibernate(?MODULE, resume, [Self, proc_lib]) end),
    parked("proc_lib", PL),
    PL ! hello,
    woken("proc_lib", proc_lib),

    T0 = spawn(?MODULE, tail_only, []),
    parked("tail_only", T0),
    exited("tail_only", T0),

    T1 = spawn(fun() -> R = tail_last(Self), Self ! {tail_last, R} end),
    receive {ref, _} -> ok end,
    parked("tail_last", T1),
    T1 ! wake,
    woken("tail_last", tail_last),

    F = spawn(fun() -> erlang:hibernate() end),
    parked("tail_fun", F),
    exited("tail_fun", F),

    A0 = spawn(fun() -> erlang:apply(id(erlang), id(hibernate), []) end),
    parked("apply_tail", A0),
    exited("apply_tail", A0),

    A1 = spawn(fun() -> R = erlang:apply(id(erlang), id(hibernate), []),
                        Self ! {apply_body, R} end),
    parked("apply_body", A1),
    A1 ! wake,
    woken("apply_body", apply_body),

    S0 = spawn(erlang, hibernate, []),
    parked("spawn_mfa", S0),
    exited("spawn_mfa", S0),

    S1 = spawn(fun erlang:hibernate/0),
    parked("spawn_extfun", S1),
    exited("spawn_extfun", S1),
    halt(0).
"#;
const MODULE: &str = "dream_hibernate_location_probe";

/// The `Tag -> Term` lines a probe run printed.
fn verdicts(stdout: &str) -> Vec<&str> {
    stdout
        .lines()
        .filter(|line| line.contains(" -> "))
        .collect()
}

#[test]
fn hibernating_processes_report_and_wake_like_otp() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let dir = tempdir("hibernate-location");
    support::erlc(
        &otp.root().join("bin").join("erlc"),
        &dir,
        &[(MODULE, PROBE)],
    );
    let eval = format!("{MODULE}:main().");
    let run = |command: &mut Command| {
        let output = support::output_bounded(command, Duration::from_secs(60));
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        assert!(
            output.status.success(),
            "probe failed: {:?}\nstdout:\n{stdout}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        stdout
    };
    let oracle = run(Command::new(support::tool_bin(otp.root(), "erl"))
        .args(["-noshell", "-pa"])
        .arg(&*dir)
        .args(["-eval", &eval]));
    let expected = verdicts(&oracle);
    // The shapes this test is about, as the pinned OTP prints them.
    for line in [
        "hibernate_3 -> [{status,waiting},{current_function,{erlang,hibernate,3}},\
         {current_location,{erlang,hibernate,3,[]}},{current_stacktrace,[]}]",
        "hibernate_3_wake -> hello",
        "tail_only_exit -> normal",
        "tail_last_wake -> ok",
        "apply_body_wake -> ok",
    ] {
        assert!(
            expected.contains(&line),
            "the pinned OTP oracle changed shape, missing {line}:\n{oracle}"
        );
    }
    for prefix in [
        "gen_server -> [{status,waiting},{current_function,{gen_server,loop_hibernate,4}}",
        "tail_only -> [{status,waiting},{current_function,{dream_hibernate_location_probe,tail_only,0}}",
        "apply_tail -> [{status,waiting},{current_function,{erlang,hibernate,0}}",
        "spawn_mfa -> [{status,waiting},{current_function,{erlang,hibernate,0}}",
        "spawn_extfun -> [{status,waiting},{current_function,{erlang,hibernate,0}}",
    ] {
        assert!(
            expected.iter().any(|line| line.starts_with(prefix)),
            "the pinned OTP oracle changed shape, missing {prefix}:\n{oracle}"
        );
    }

    let observed = run(Command::new(support::dream_bin())
        .args(["erl", "-noshell", "-pa"])
        .arg(&*dir)
        .args(["-eval", &eval]));
    assert_eq!(
        verdicts(&observed),
        expected,
        "DREAM diverged from the pinned OTP oracle.\nDREAM:\n{observed}\nOTP:\n{oracle}"
    );
}
