//! Differential: a signal to a process homed on another scheduler arrives at
//! event latency, not at poll latency, DREAM vs the pinned OTP 29.
//!
//! ## The defect this pins
//!
//! `exit(Pid, kill)` on a process the killer does not share a scheduler with
//! is a cross-thread handoff: the killer's scheduler stages the exit into the
//! victim's inbox and pokes the victim's home scheduler; that scheduler kills
//! the victim and stages the `'DOWN'` back, poking the killer's home in turn.
//! Both pokes ride `sched_inbox_notify`.
//!
//! The boot-eval driver (`BootExecutor` -> `drive_until_exit`, which is what
//! runs `erl -eval`, `escript`, `elixir`, and every corpus suite) parked on a
//! drained run queue with `park_idle`, i.e. `thread::park_timeout`. Only the
//! socket-delivery registry registers an `unpark` callback there, so the
//! sibling's poke could not shorten the wait: the `'DOWN'` sat staged until
//! the 10 ms cross-scheduler poll interval expired. Killing 5 000 parked
//! processes one at a time took 8 ms on OTP and 15-26 s on DREAM, at a p99 of
//! 11.2-11.6 ms -- a fixed ~10 ms stall whose FREQUENCY grew with the live
//! process count rather than a cost that grew per signal. Under `+S 1` there
//! is no sibling and no defect, which is why no single-scheduler test could
//! see it.
//!
//! ## Why it mattered beyond the microbenchmark
//!
//! A signal that is merely slow presents as a timeout. `ets_SUITE:evil_rename`
//! tears down 30 000 processes through `spawn_logger`'s `exit(Proc, kill)` +
//! `receive 'DOWN' after 5000`; one signal past that patience crashes the
//! logger and strands the case with the run queue drained. Any
//! `gen_server:call` across a scheduler boundary paid the same interval.
//!
//! OTP has no such interval: enqueueing onto a sibling's run queue calls
//! `smp_notify_inc_runq` -> `wake_scheduler` -> `ssi_wake` ->
//! `erts_sched_finish_poke` (`erts/emulator/beam/erl_process.c`), which
//! interrupts the sleeping scheduler's pollset or sets its thread event.
//!
//! ## What this test asserts, and what it deliberately does not
//!
//! It bounds the 90th-percentile wait, not the total and not the median. The
//! stall is a PLATEAU at the park interval rather than a cost, so the shape it
//! produces is scheduler-count-dependent everywhere except the upper tail:
//! measured on this build at 2, 4, and 8 schedulers, the defect put p50 at
//! 909 / 10 583 / 10 502 us but p90 at 11 193 / 11 187 / 11 096 us. The same
//! probe on a healthy engine measures p90 = 540 us (2 us on OTP). One
//! statistic therefore separates the two states by a factor of twenty at every
//! scheduler count, which a total-time or median bound does not.
//!
//! The ceiling is a hang detector in the shape of the corpus tier's
//! `budget_secs`, not a speed comparison against OTP -- see
//! `docs/stewardship/test-discipline.md` on wall-clock evidence. It sits well
//! above what a healthy engine needs even on a heavily loaded host and well
//! below the plateau, and it must not be tightened toward either. `+S 4` is
//! forced on both engines so the host's core count does not decide what the
//! probe can see.

mod support;

use support::{otp_root, tempdir};

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// How many parked processes the probe kills, one at a time.
///
/// Large enough that the stall frequency is unmistakable (the defect put 70%
/// of these over a millisecond at `+S 4`), small enough that a healthy engine
/// finishes the whole loop in well under a second.
const VICTIMS: u64 = 2_000;

/// Wall bound for the whole probe process, including VM boot.
///
/// Generous, because it is not the discriminator: the defect finished the loop
/// in ~15 s at this victim count, which no wall bound loose enough to be safe
/// would catch. It only stops a genuine hang from holding the test.
const WALL: Duration = Duration::from_secs(90);

/// Ceiling on the 90th-percentile wait, in microseconds.
///
/// OTP measures 2 us and this build measures 540 us healthy (a debug VM;
/// release is ~80 us). The defect measured 11 100-11 200 us at every
/// scheduler count. The ceiling leaves room for a loaded host -- the worst
/// healthy sample observed while five parallel builds saturated this machine
/// was 1 792 us -- while staying a factor of two-and-a-half under the
/// plateau. Nothing between those is a state either engine has ever been in.
const CEILING_P90_US: u64 = 4_000;

/// Spawn `VICTIMS` processes parked in `receive`, then kill them one at a
/// time, timing each `exit(P, kill)` to its `'DOWN'`.
///
/// One at a time is the point: it serialises the round trip so every wait is a
/// full cross-scheduler handoff and back, with nothing else on either run
/// queue to mask the park. An ordinary `receive`-parked victim is used rather
/// than a hibernating one because the defect is not hibernate-specific.
const PROBE_SRC: &str = r#"-module(dream_killwake_probe).
-export([main/0]).

main() ->
    N = 2000,
    Victims = [spawn(fun () -> receive _ -> ok end end) || _ <- lists:seq(1, N)],
    Waits = [kill_one(V) || V <- Victims],
    Sorted = lists:sort(Waits),
    Over = length([W || W <- Waits, W > 1000]),
    io:format("p50_us   -> ~p~n", [lists:nth(round(N * 0.5), Sorted)]),
    io:format("p90_us   -> ~p~n", [lists:nth(round(N * 0.9), Sorted)]),
    io:format("max_us   -> ~p~n", [lists:last(Sorted)]),
    io:format("over1ms  -> ~p~n", [Over]),
    io:format("done~n"),
    halt(0).

kill_one(Victim) ->
    Ref = erlang:monitor(process, Victim),
    Start = erlang:monotonic_time(microsecond),
    exit(Victim, kill),
    receive {'DOWN', Ref, process, Victim, _} -> ok end,
    erlang:monotonic_time(microsecond) - Start.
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
        .args(["-eval", "dream_killwake_probe:main()."])
        // Four schedulers on both engines: the handoff this measures does not
        // exist at one, and the host's core count must not decide whether the
        // test can see the defect.
        .env("ERL_FLAGS", "+S 4")
        .env("DREAM_OTP_ROOT", otp_root)
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off");
    command
}

fn assert_within_ceiling(label: &str, run: &Run, guidance: &str) {
    assert!(
        !run.timed_out,
        "{label} must kill {VICTIMS} parked processes within {WALL:?} (took {:?}):\n{}",
        run.elapsed, run.text
    );
    let p90 = value(&run.text, "p90_us");
    assert!(
        p90 <= CEILING_P90_US,
        "{label} waited {p90} us at the 90th percentile for a cross-scheduler `'DOWN'`, over the \
         {CEILING_P90_US} us ceiling.{guidance}\n{}",
        run.text
    );
}

#[test]
fn dream_cross_scheduler_signals_arrive_at_event_latency() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("cross-scheduler-signal-wake");
    let erlc = otp_root.join("bin").join("erlc");
    compile(&erlc, &dir, "dream_killwake_probe", PROBE_SRC);

    // The oracle establishes that the probe measures something both engines
    // can do quickly, so a failure below is DREAM's rather than the probe
    // asking for the impossible.
    let oracle = run_bounded(erl_command(
        otp_root.join("bin").join("erl"),
        false,
        &otp_root,
        &dir,
    ));
    assert_within_ceiling(
        "the OTP oracle",
        &oracle,
        " The probe is measuring the host, not the VM.",
    );

    let dream = run_bounded(erl_command(support::dream_bin(), true, &otp_root, &dir));
    assert_within_ceiling(
        "DREAM",
        &dream,
        " A cross-scheduler signal is an EVENT: the routing scheduler pokes the destination's \
         `sched_inbox_notify` after staging it. A tail at the poll interval means something is \
         waiting that interval out instead -- check that the boot driver's idle loop still parks \
         with `park_scheduler_idle` (which selects on that notify) rather than `park_idle` \
         (`thread::park_timeout`, which no notify can shorten) on its cross-scheduler arm.",
    );
}
