//! Differential: `trace/3`'s one-tracer rule (`start_trace`, erl_bif_trace.c)
//! for tracers a process inherited, DREAM vs pinned OTP 29. A process that
//! took a tracer through `set_on_spawn`, `set_on_link` or
//! `trace(new_processes, ...)` keeps it against a call naming another live
//! tracer: one target is a `badarg`, a bulk spec skips it, and once the first
//! tracer has died the call succeeds. The probe retraces right after `spawn/1`
//! returns, as OTP's spawn hands the child its tracers before it returns.

#[allow(unused_imports)]
use crate::support;

use support::{erlc, otp_root, tempdir};

const PROBE_SRC: &str = r#"-module(dream_tracer_conflict_probe).
-export([main/0]).
line(L, V) -> io:format("~s -> ~0p~n", [L, V]).
t(F) -> try F() catch C:R -> {C, R} end.
sink() -> receive stop -> ok; _ -> sink() end.
idle() -> receive stop -> ok; {spawn_child, From} -> From ! {child, spawn(fun idle/0)}, idle(); {link_to, Pid, From} -> link(Pid), From ! linked, idle() end.
main() ->
    logger:set_primary_config(level, none),
    T1 = spawn(fun sink/0), T2 = spawn(fun sink/0),
    %% set_on_spawn
    P = spawn(fun idle/0),
    1 = erlang:trace(P, true, [send, set_on_spawn, {tracer, T1}]),
    P ! {spawn_child, self()},
    C = receive {child, X} -> X end,
    line("spawn_child_tracer", erlang:trace_info(C, tracer) =:= {tracer, T1}),
    line("spawn_child_retrace", t(fun() -> erlang:trace(C, true, [send, {tracer, T2}]) end)),
    %% set_on_link
    P2 = spawn(fun idle/0), L = spawn(fun idle/0),
    1 = erlang:trace(P2, true, [send, set_on_link, {tracer, T1}]),
    P2 ! {link_to, L, self()},
    receive linked -> ok end,
    timer:sleep(20),
    line("link_target_tracer", erlang:trace_info(L, tracer) =:= {tracer, T1}),
    line("link_target_retrace", t(fun() -> erlang:trace(L, true, [send, {tracer, T2}]) end)),
    %% new_processes
    erlang:trace(new_processes, true, [send, {tracer, T1}]),
    N = spawn(fun idle/0),
    erlang:trace(new_processes, false, [all]),
    line("new_proc_retrace", t(fun() -> erlang:trace(N, true, [send, {tracer, T2}]) end)),
    %% A bulk spec skips them.
    Before = length(processes()),
    Bulk = erlang:trace(existing_processes, true, [send, {tracer, T2}]),
    line("bulk_skips", Before - Bulk),
    erlang:trace(existing_processes, false, [all]),
    %% Once T1 is gone, T2 may take over.
    exit(T1, kill), timer:sleep(20),
    line("after_tracer_death", t(fun() -> erlang:trace(C, true, [send, {tracer, T2}]) end)),
    halt(0).
"#;

#[test]
fn inherited_tracers_keep_their_tracee_like_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let code_dir = tempdir("tracer-conflict");
    erlc(
        &otp_root.join("bin").join("erlc"),
        &code_dir,
        &[("dream_tracer_conflict_probe", PROBE_SRC)],
    );
    support::assert_erl_eval_matches_otp(
        "inherited tracer conflict",
        &otp_root,
        &code_dir,
        &[],
        "dream_tracer_conflict_probe:main().",
        &[],
        7,
    );
}
