//! Differential: a process spinning in a self-tail-recursive loop must still
//! observe the signals sent to it, DREAM vs the pinned OTP 29.
//!
//! ## The defect this pins
//!
//! OTP handles a process's incoming signals from the scheduler's reduction
//! accounting, not only at `receive`: `erts_schedule`
//! (`erts/emulator/beam/erl_process.c`) calls `erts_proc_sig_handle_incoming`
//! and charges the work against the slot's reduction budget. So a process
//! running a loop that never receives anything still dies when it is sent an
//! exit signal, and still answers a system task. DREAM's interpreter does the
//! same at its own reduction boundary: the yield in the dispatch loop runs
//! `drain_signals` before it surrenders the slot.
//!
//! The leaf JIT reaches that same boundary through different code. A self-tail
//! loop the JIT admitted spends its whole reduction burst inside native code
//! and reports `LeafJitOutcome::Yielded` (or a `NativeRecursionYield`); those
//! call sites turned the outcome straight into `InterpError::Yielded` with no
//! drain, so the process was scheduled forever without ever looking at its
//! signal queue:
//!
//!   - `exit(Pid, kill)` marked it not-alive and never terminated it, so
//!     `is_process_alive/1` answered `false` while the loop kept running and
//!     the pid stayed in `erlang:processes/0`;
//!   - a linked, `trap_exit` parent never received the `{'EXIT', Pid, Reason}`
//!     the exit owed it;
//!   - `erlang:garbage_collect(Pid)` blocked forever, because its
//!     `request_system_task` reply is produced by the target's own drain and
//!     `erlang:garbage_collect/2` waits in a `receive` with no `after`.
//!
//! `unsafe-jit` is default-on for the default-feature binary (ADR 0024), so this is the
//! default execution path for any hot loop the JIT admits, and an unkillable
//! busy loop is a BEAM-compat break rather than a performance question.
//!
//! ## What the probe does
//!
//! Five loop shapes, because the JIT's admission decision is not uniform across
//! them and the shapes that stay interpreted still die correctly -- a probe
//! that used one shape could measure the healthy one and see nothing. The set
//! is a zero-arity bare loop, a one-argument loop that rebinds nothing, two
//! that carry arithmetic, and `erts/emulator/test/process_SUITE`'s own
//! `etwice_low/0` spinner, kept under its upstream name.
//!
//! Each shape is spawned, given time to become hot, killed, and checked for
//! termination. The probe then replays the `exit_twice/1` shape (linked +
//! `trap_exit`, expecting the `{'EXIT', Low, first}` OTP promises) and asks a
//! live spinner to garbage-collect.
//!
//! Every line the probe prints is a count of things OTP guarantees, so a
//! healthy engine reports zeros, and running the identical probe on the pinned
//! OTP first proves the probe is not asking for more than the reference gives.

mod support;

use support::{otp_root, tempdir};

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Wall bound for the whole probe process, including VM boot.
///
/// Not the discriminator: the probe bounds every one of its own waits and
/// prints counts either way. This only stops a genuine hang from holding the
/// test open.
const WALL: Duration = Duration::from_secs(180);

const PROBE_SRC: &str = r#"-module(dream_jit_tailloop_probe).
-export([main/0, bare/0, same/1, dec/1, inc/1, etwice_low/0]).

%% How long a lost signal is allowed to look like a slow one. A healthy engine
%% terminates the target in well under a millisecond.
-define(PATIENCE, 4000).

%% How long each spinner runs before it is signalled, so the loop passes the
%% JIT's hotness threshold and the compiled body is the one under test.
-define(WARMUP, 300).

%% The five loop shapes. `etwice_low/0` is process_SUITE's own spinner, kept
%% under its upstream name so the corpus case this pins is recognisable here.
bare() -> bare().
same(X) -> same(X).
dec(N) -> dec(N - 1).
inc(N) -> inc(N + 1).
etwice_low() -> etwice_low().

main() ->
    Shapes = [{bare, fun () -> bare() end},
              {same, fun () -> same(x) end},
              {dec, fun () -> dec(0) end},
              {inc, fun () -> inc(0) end},
              {etwice_low, fun () -> etwice_low() end}],
    Survivors = lists:sum([survives_kill(Name, Fun) || {Name, Fun} <- Shapes]),
    io:format("survived_kill   -> ~p~n", [Survivors]),
    io:format("lost_exit       -> ~p~n", [lost_linked_exit()]),
    io:format("unanswered_gc   -> ~p~n", [unanswered_gc()]),
    io:format("shapes          -> ~p~n", [length(Shapes)]),
    io:format("done~n"),
    halt(0).

%% 1 when the process is still running its loop a patience interval after it
%% was killed. `exit(Pid, kill)` is untrappable, so OTP always answers 0.
survives_kill(Name, Fun) ->
    P = spawn(Fun),
    timer:sleep(?WARMUP),
    exit(P, kill),
    case await_gone(P, ?PATIENCE) of
        true ->
            0;
        false ->
            io:format("~p survived exit/2 kill (alive=~p, in_processes=~p, info=~p)~n",
                      [Name, is_process_alive(P), lists:member(P, processes()),
                       process_info(P, [status, current_function, reductions])]),
            1
    end.

await_gone(P, Patience) ->
    await_gone_loop(P, erlang:monotonic_time(millisecond) + Patience).

await_gone_loop(P, Deadline) ->
    case lists:member(P, processes()) of
        false ->
            true;
        true ->
            case erlang:monotonic_time(millisecond) >= Deadline of
                true -> false;
                false ->
                    timer:sleep(50),
                    await_gone_loop(P, Deadline)
            end
    end.

%% process_SUITE:exit_twice/1's own shape: a high-priority process sends two
%% exits to a linked spinner and the trapping parent must see the FIRST reason.
lost_linked_exit() ->
    process_flag(trap_exit, true),
    Low = spawn_link(fun () -> etwice_low() end),
    timer:sleep(?WARMUP),
    _High = spawn_link(fun () ->
                               process_flag(priority, high),
                               exit(Low, first),
                               exit(Low, second)
                       end),
    Lost = receive
               {'EXIT', Low, first} -> 0;
               {'EXIT', Low, Other} ->
                   io:format("linked EXIT carried ~p, not first~n", [Other]),
                   1
           after ?PATIENCE ->
               io:format("no linked EXIT from ~p (alive=~p, in_processes=~p)~n",
                         [Low, is_process_alive(Low), lists:member(Low, processes())]),
               1
           end,
    process_flag(trap_exit, false),
    Lost.

%% `erlang:garbage_collect(Pid)` is a system task the TARGET answers from its
%% own signal drain, and `erlang:garbage_collect/2` waits for that reply in a
%% `receive` with no `after`. A spinner that never drains hangs its caller
%% forever -- which is how one leaked process wedges a whole suite.
unanswered_gc() ->
    P = spawn(fun () -> bare() end),
    timer:sleep(?WARMUP),
    Me = self(),
    Asker = spawn(fun () -> Me ! {gc, erlang:garbage_collect(P)} end),
    Result = receive
                 {gc, true} -> 0;
                 {gc, Other} ->
                     io:format("garbage_collect/1 answered ~p~n", [Other]),
                     1
             after ?PATIENCE ->
                 io:format("garbage_collect/1 on a spinning process never answered~n"),
                 1
             end,
    exit(Asker, kill),
    exit(P, kill),
    Result.
"#;

struct Run {
    text: String,
    timed_out: bool,
    elapsed: Duration,
}

fn run_bounded(mut command: Command) -> Run {
    let started = Instant::now();
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn probe");
    let mut timed_out = false;
    loop {
        match child.try_wait().expect("poll probe") {
            Some(_) => break,
            None if started.elapsed() >= WALL => {
                let _ = child.kill();
                timed_out = true;
                break;
            }
            None => std::thread::sleep(Duration::from_millis(100)),
        }
    }
    let out = child.wait_with_output().expect("collect probe");
    Run {
        text: format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
        timed_out,
        elapsed: started.elapsed(),
    }
}

/// The number the probe printed for one line prefix.
fn value(text: &str, prefix: &str) -> u64 {
    text.lines()
        .map(str::trim)
        .find_map(|line| line.strip_prefix(prefix))
        .and_then(|rest| rest.split("->").nth(1))
        .map(str::trim)
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or_else(|| panic!("the probe must print a `{prefix}` line:\n{text}"))
}

fn compile(erlc: &Path, dir: &Path, name: &str, source: &str) {
    let path = dir.join(format!("{name}.erl"));
    std::fs::write(&path, source).expect("write probe source");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&path)
        .status()
        .expect("run erlc");
    assert!(status.success(), "the pinned erlc must compile {name}.erl");
}

fn erl_command(binary: PathBuf, dream: bool, otp_root: &Path, dir: &Path) -> Command {
    let mut command = Command::new(binary);
    if dream {
        command.arg("erl");
    }
    command
        .args(["-noshell", "-pa"])
        .arg(dir)
        .args(["-eval", "dream_jit_tailloop_probe:main()."])
        .env("DREAM_OTP_ROOT", otp_root)
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off");
    command
}

fn assert_signals_reach_the_loop(label: &str, run: &Run, guidance: &str) {
    assert!(
        !run.timed_out,
        "{label} must finish the probe within {WALL:?} (took {:?}):\n{}",
        run.elapsed, run.text
    );
    let shapes = value(&run.text, "shapes");
    assert!(shapes > 0, "{label} measured no loop shapes:\n{}", run.text);
    let survived = value(&run.text, "survived_kill");
    let lost_exit = value(&run.text, "lost_exit");
    let unanswered_gc = value(&run.text, "unanswered_gc");
    assert!(
        survived == 0 && lost_exit == 0 && unanswered_gc == 0,
        "{label}: {survived} of {shapes} self-tail loops survived an untrappable \
         `exit(Pid, kill)`, {lost_exit} linked EXIT signals were lost, and {unanswered_gc} \
         `erlang:garbage_collect/1` requests went unanswered. All three are OTP \
         guarantees.{guidance}\n{}",
        run.text
    );
}

#[test]
fn dream_delivers_signals_to_a_process_spinning_in_a_self_tail_loop() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("jit-tail-loop-exit-signal");
    let erlc = otp_root.join("bin").join("erlc");
    compile(&erlc, &dir, "dream_jit_tailloop_probe", PROBE_SRC);

    // The oracle establishes that the probe asks for something the reference
    // implementation delivers, so a failure below is DREAM's.
    let oracle = run_bounded(erl_command(
        otp_root.join("bin").join("erl"),
        false,
        &otp_root,
        &dir,
    ));
    assert_signals_reach_the_loop(
        "the OTP oracle",
        &oracle,
        " The probe is asking for more than the reference implementation guarantees.",
    );

    let dream = run_bounded(erl_command(support::dream_bin(), true, &otp_root, &dir));
    assert_signals_reach_the_loop(
        "DREAM",
        &dream,
        " A reduction boundary reached inside JIT'd native code is still a reduction \
         boundary: every `LeafJitOutcome::Yielded` / `NativeRecursionYield` call site must \
         drain the signal queue before it surrenders the slot, exactly as the interpreter's \
         own boundary in the dispatch loop does.",
    );
}
