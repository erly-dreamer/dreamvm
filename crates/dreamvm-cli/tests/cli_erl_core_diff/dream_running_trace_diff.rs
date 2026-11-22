//! Differential: the `running` and `exiting` trace events of a process,
//! DREAM vs pinned OTP 29.
//!
//! OTP reports `{trace, Pid, in, MFA}` when a traced process is scheduled in
//! and `{trace, Pid, out, MFA}` when it is scheduled out still alive
//! (`trace_sched`, `erl_trace.c`; `schedule`, `erl_process.c`). A process that
//! exits reports no `out`: with `exiting` it reports `{trace, Pid, out_exited,
//! 0}` last (`erts_continue_exit_process`). A process killed while it waits is
//! scheduled in to exit, so it reports `in` first. The probe covers a normal
//! exit, a receive in between, an abnormal exit, kills and exit signals while
//! waiting, and an exit that signals links. With `receive` traced too, a message
//! is traced once its process is scheduled in to handle it, after `in`: also
//! when it arrived while the process was suspended, or just before a kill.

#[allow(unused_imports)]
use crate::support;

use support::{erlc, otp_root, tempdir};

const PROBE_SRC: &str = r#"-module(dream_running_probe).
-export([main/0, worker/1]).

%% `running` and `exiting` trace events of processes (`trace_sched`,
%% `erl_trace.c`; `schedule`, `erts_continue_exit_process`, `erl_process.c`).

line(Label, Value) -> io:format("~s -> ~0p~n", [Label, Value]).

%% A spawned process may run on another scheduler: `erlang:yield/0` does not
%% make it reach its receive, and a first turn after `trace/3` is traced.
waiting(Pid) ->
    case process_info(Pid, status) of
        {status, waiting} -> ok;
        _ -> erlang:yield(), waiting(Pid)
    end.

collect(Pid) ->
    Ref = erlang:trace_delivered(Pid),
    receive {trace_delivered, Pid, Ref} -> ok end,
    drain(Pid, []).
drain(Pid, Acc) ->
    receive
        {trace, Pid, What, Where} -> drain(Pid, [{What, Where} | Acc])
    after 100 -> lists:reverse(Acc)
    end.

worker(Mode) ->
    receive go -> ok end,
    case Mode of
        normal -> ok;
        crash -> exit(boom);
        wait -> receive stop -> ok end
    end.

run(Flags, Mode) ->
    Me = self(),
    Pid = spawn(?MODULE, worker, [Mode]),
    waiting(Pid),
    1 = erlang:trace(Pid, true, [{tracer, Me} | Flags]),
    Ref = monitor(process, Pid),
    Pid ! go,
    case Mode of wait -> timer:sleep(50), Pid ! stop; _ -> ok end,
    receive {'DOWN', Ref, _, _, _} -> ok end,
    collect(Pid).

main() ->
    line("running_normal", run([running], normal)),
    line("running_wait", run([running], wait)),
    line("exiting_normal", run([exiting], normal)),
    line("both_normal", run([running, exiting], normal)),
    line("both_crash", run([running, exiting], crash)),
    line("killed_waiting", begin
        Me = self(),
        K = spawn(fun() -> receive _ -> ok end end),
        waiting(K),
        1 = erlang:trace(K, true, [running, exiting, {tracer, Me}]),
        R = monitor(process, K),
        exit(K, kill),
        receive {'DOWN', R, _, _, _} -> ok end,
        collect(K) end),
    line("exit_signal_waiting", begin
        Me2 = self(),
        K2 = spawn(fun() -> receive _ -> ok end end),
        waiting(K2),
        1 = erlang:trace(K2, true, [running, exiting, {tracer, Me2}]),
        R2 = monitor(process, K2),
        exit(K2, bye),
        receive {'DOWN', R2, _, _, _} -> ok end,
        collect(K2) end),
    line("linked_exit", begin
        Me3 = self(),
        K3 = spawn(fun() -> receive go -> [spawn_link(fun() -> receive _ -> ok end end) || _ <- lists:seq(1, 3)], exit(down) end end),
        waiting(K3),
        1 = erlang:trace(K3, true, [running, exiting, {tracer, Me3}]),
        R3 = monitor(process, K3),
        K3 ! go,
        receive {'DOWN', R3, _, _, _} -> ok end,
        collect(K3) end),
    %% A message is traced as received once its process is scheduled in to
    %% handle it: `in` first (`trace_schedule_in`, then
    %% `erts_proc_sig_handle_incoming`).
    line("receive_after_in", run([running, 'receive'], wait)),
    line("receive_while_suspended", begin
        S = spawn(?MODULE, worker, [wait]),
        waiting(S),
        1 = erlang:trace(S, true, [running, exiting, 'receive', {tracer, self()}]),
        erlang:suspend_process(S),
        S ! early,
        S ! go,
        timer:sleep(20),
        RS = monitor(process, S),
        true = erlang:resume_process(S),
        timer:sleep(20),
        S ! stop,
        receive {'DOWN', RS, _, _, _} -> ok end,
        collect(S) end),
    line("receive_then_killed_suspended", begin
        KS = spawn(fun() -> receive never -> ok end end),
        waiting(KS),
        1 = erlang:trace(KS, true, [running, exiting, 'receive', {tracer, self()}]),
        erlang:suspend_process(KS),
        KS ! early,
        timer:sleep(20),
        RKS = monitor(process, KS),
        exit(KS, kill),
        receive {'DOWN', RKS, _, _, _} -> ok end,
        collect(KS) end),
    line("receive_then_killed_waiting", begin
        KW = spawn(fun() -> receive never -> ok end end),
        waiting(KW),
        1 = erlang:trace(KW, true, [running, exiting, 'receive', {tracer, self()}]),
        RKW = monitor(process, KW),
        KW ! early,
        exit(KW, kill),
        receive {'DOWN', RKW, _, _, _} -> ok end,
        collect(KW) end),
    halt(0).
"#;

#[test]
fn running_and_exiting_events_match_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let code_dir = tempdir("running-trace");
    erlc(
        &otp_root.join("bin").join("erlc"),
        &code_dir,
        &[("dream_running_probe", PROBE_SRC)],
    );
    support::assert_erl_eval_matches_otp(
        "running trace",
        &otp_root,
        &code_dir,
        &[],
        "dream_running_probe:main().",
        &[],
        12,
    );
}
