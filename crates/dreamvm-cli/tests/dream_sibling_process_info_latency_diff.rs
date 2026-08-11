//! Differential: asking a SIBLING scheduler about one of its processes,
//! DREAM vs the pinned OTP 29.
//!
//! ## The defect this pins
//!
//! `process_info/2` on a process homed on another scheduler answered at idle
//! poll latency instead of when the answer arrived. The whole cross-scheduler
//! round trip -- route the request, wake the owner, resolve, route the reply,
//! wake the requester, fill the reply slot -- took about 60 microseconds. Then
//! the requester's scheduler parked again on top of the completed trap, because
//! its `resume_completed_traps` pass runs before `drain_scheduler_inbox` and so
//! could not see a reply the same slot had just drained. Nothing was left to
//! wake it: the poke that carried the reply had already been spent waking it
//! for that drain. The caller waited out whatever unrelated event came next, up
//! to the 10 ms idle park cap.
//!
//! Measured at `+S 8` on a quiet host, p50 of 120 samples:
//!
//! ```text
//!                                          before      after   OTP 29.0.5
//! process_info(Sibling, registered_name)   2078 us      7 us      0 us
//! process_info(Sibling, current_function)  2098 us     12 us      1 us
//! suspend_process + resume_process         4192 us     12 us      1 us
//! ```
//!
//! `suspend_process` + `resume_process` is two round trips and cost exactly
//! twice, which is what identified this as a per-round-trip latency rather than
//! work.
//!
//! ## Why both bounds, and why neither alone
//!
//! The defect is a **sleep**: the answer was already in hand and the scheduler
//! was parked on top of it. A sleep does not shrink with an optimised build,
//! while everything around it does, so the two candidate bounds fail in
//! opposite directions and the test carries both.
//!
//! Measured with this probe, p50, defect build against fixed build:
//!
//! ```text
//!                            release            debug
//!                        defect  fixed     defect  fixed
//! process_info(Sibling)    2078      6       2229    159
//! message round trip         13     14        296    318
//! ratio                     160    0.4        7.5    0.5
//! ```
//!
//! An absolute ceiling alone is uncomfortable: the fixed debug value is 159 us
//! and the defect is 2229 us, so there is only about one order of magnitude of
//! room, and a slow CI host eats into it from below. A ratio alone is
//! uncomfortable too: it is 160 in release but only 7.5 in debug, because the
//! healthy denominator got 24 times slower while the defect stayed put.
//!
//! Together they are comfortable. Every measured pass is at least six times
//! inside both bounds, and every measured defect is at least twice outside
//! both.
//!
//! ## Why a same-scheduler measurement would prove nothing
//!
//! A local target's `process_info` never leaves the caller's scheduler: the
//! layer-6 keys are read straight out of the local table and no trap is taken
//! at all. It answered in 1 microsecond throughout, defect and all. The probe
//! therefore makes its targets burn reductions so the balancer moves them off
//! the spawner's scheduler, and **fails outright** if they did not spread --
//! an accidentally-single-scheduler run reproduces exactly the conditions under
//! which the defect is invisible, so it must not be allowed to report success.

mod support;

use support::{otp_root, tempdir};

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Schedulers forced on both engines.
///
/// Above one, because the defect does not exist at one. Comfortably under the
/// smallest CI core count, so every scheduler has a core to run a migrated
/// target on.
const SCHEDULERS: u32 = 8;

/// Absolute p50 ceiling for one sibling `process_info`, in microseconds.
///
/// Six times the slowest measured pass (159 us, debug) and a bit over twice
/// under the smallest measured defect (2229 us, debug). This is the bound that
/// still bites when an optimised build has made the ratio's denominator so
/// small that a fixed wait no longer stands out against it.
const MAX_P50_US: u64 = 1000;

/// How much more a sibling `process_info` may cost than a message round trip to
/// that same sibling process.
///
/// Both are the same pair of thread wakeups between the same two schedulers, so
/// a correct engine charges about the same for each. Measured 0.4x in release
/// and 0.5x in debug after the fix, against 160x and 7.5x before it. Three is
/// six times above every pass and two and a half times under the smallest
/// defect. This is the bound that still bites on a slow host, where an absolute
/// ceiling has to be loosened.
const MAX_RATIO_OVER_PING_PONG: u64 = 3;

/// Distinct schedulers the targets must be seen on for the run to count.
const MIN_SCHEDULERS_OBSERVED: usize = 2;

/// Wall bound for the whole probe process, including VM boot.
const WALL: Duration = Duration::from_secs(120);

/// Spawn parked targets, let the balancer scatter them, then time three things
/// against one sibling-owned target: a message round trip, `process_info/2`,
/// and `suspend_process/1` + `resume_process/1`.
///
/// The targets burn reductions before reporting because a process that answers
/// immediately answers on its spawner's scheduler, and the whole point is to
/// ask about one that lives somewhere else. `burn/1` is a countdown rather than
/// a sleep because a sleeping process is not work the balancer will move.
///
/// `suspend_process` + `resume_process` is carried because it is two round
/// trips where `process_info` is one. Reporting both is what distinguishes a
/// per-round-trip latency from a fixed startup cost, and it keeps a second,
/// independent coordination-signal user in the pin.
const PROBE_SRC: &str = r#"-module(dream_sibling_pi_probe).
-export([main/0]).

-define(TARGETS, 40).
-define(SAMPLES, 120).

main() ->
    Self = self(),
    _ = [spawn(fun () -> target(Self) end) || _ <- lists:seq(1, ?TARGETS)],
    Rows = collect(?TARGETS, []),
    Mine = erlang:system_info(scheduler_id),
    Scheds = lists:usort([S || {S, _} <- Rows]),
    Siblings = [P || {S, P} <- Rows, S =/= Mine],
    io:format("schedulers -> ~p~n", [length(Scheds)]),
    io:format("siblings   -> ~p~n", [length(Siblings)]),
    case Siblings of
        [] ->
            %% Nothing landed off the caller's scheduler. Report it and let the
            %% harness fail the run; do not invent a measurement.
            io:format("ping_pong  -> 0~n"),
            io:format("info       -> 0~n"),
            io:format("suspend    -> 0~n"),
            io:format("local_info -> 0~n"),
            io:format("done~n"),
            halt(0);
        [Sib | _] ->
            Local = [P || {S, P} <- Rows, S =:= Mine],
            io:format("ping_pong  -> ~p~n", [p50(fun () -> ping(Sib) end)]),
            io:format("info       -> ~p~n",
                      [p50(fun () -> erlang:process_info(Sib, registered_name) end)]),
            io:format("suspend    -> ~p~n",
                      [p50(fun () ->
                                   erlang:suspend_process(Sib),
                                   erlang:resume_process(Sib)
                           end)]),
            io:format("local_info -> ~p~n",
                      [case Local of
                           [] -> 0;
                           [L | _] ->
                               p50(fun () ->
                                           erlang:process_info(L, registered_name)
                                   end)
                       end]),
            io:format("done~n"),
            halt(0)
    end.

%% Median of ?SAMPLES timings of F, in microseconds. The median rather than the
%% mean because one descheduled sample must not decide the verdict.
%%
%% The sleep before each sample is load-bearing and must not be removed to make
%% the test faster. It is what lets both schedulers go idle and park, which is
%% the condition the defect lives in and the condition a real caller is in:
%% `qlc_SUITE`'s `pps/0` runs between test cases, not in a tight loop. Hammering
%% the same call back to back keeps both schedulers warm enough that they never
%% park, which hides the defect completely -- measured at 121 us hammering
%% against 2085 us parked, on the same defective build.
p50(F) ->
    _ = F(),
    Ts = [begin
              timer:sleep(1),
              T0 = erlang:monotonic_time(microsecond),
              _ = F(),
              erlang:monotonic_time(microsecond) - T0
          end || _ <- lists:seq(1, ?SAMPLES)],
    Sorted = lists:sort(Ts),
    lists:nth(?SAMPLES div 2, Sorted).

ping(P) ->
    R = make_ref(),
    P ! {ping, self(), R},
    receive {pong, R} -> ok end.

target(Parent) ->
    burn(2000000),
    Parent ! {erlang:system_info(scheduler_id), self()},
    serve().

serve() ->
    receive
        {ping, From, R} -> From ! {pong, R}, serve();
        _ -> serve()
    end.

burn(0) -> ok;
burn(N) -> burn(N - 1).

collect(0, Acc) -> Acc;
collect(N, Acc) -> receive Row -> collect(N - 1, [Row | Acc]) end.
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
        .args(["-eval", "dream_sibling_pi_probe:main()."])
        .env("ERL_FLAGS", format!("+S {SCHEDULERS}"))
        .env("DREAM_OTP_ROOT", otp_root)
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off");
    command
}

fn assert_sibling_introspection_is_a_round_trip(label: &str, run: &Run, guidance: &str) {
    assert!(
        !run.timed_out,
        "{label} must finish the latency probe within {WALL:?} (took {:?}):\n{}",
        run.elapsed, run.text
    );

    // Guard the guard: with every target on the caller's own scheduler nothing
    // crosses a scheduler and the defect cannot appear, so such a run must fail
    // rather than pass.
    let schedulers = value(&run.text, "schedulers") as usize;
    let siblings = value(&run.text, "siblings");
    assert!(
        schedulers >= MIN_SCHEDULERS_OBSERVED && siblings > 0,
        "{label} landed every target on {schedulers} scheduler(s) with {siblings} sibling-owned, \
         so this run never asked a sibling anything and cannot tell a round trip from a poll \
         interval. Raise the burn in the probe or check that `+S {SCHEDULERS}` reached the VM; do \
         NOT relax the assertions below to make it pass.\n{}",
        run.text
    );

    let ping_pong = value(&run.text, "ping_pong").max(1);
    let info = value(&run.text, "info");
    let suspend = value(&run.text, "suspend");
    let local_info = value(&run.text, "local_info");

    assert!(
        info <= MAX_P50_US,
        "{label}: `process_info(SiblingPid, registered_name)` took {info} us at p50, over the \
         {MAX_P50_US} us ceiling. A local target's same call took {local_info} us and a message \
         round trip to the sibling took {ping_pong} us in this run.{guidance}\n{}",
        run.text
    );

    assert!(
        info <= ping_pong.saturating_mul(MAX_RATIO_OVER_PING_PONG),
        "{label}: `process_info(SiblingPid, registered_name)` took {info} us at p50 while a \
         message round trip to that same process took {ping_pong} us. Both are the same two \
         thread wakeups between the same two schedulers, so a ratio above \
         {MAX_RATIO_OVER_PING_PONG}x means the introspection is waiting on something other than \
         the answer.{guidance}\n{}",
        run.text
    );

    // Two round trips must cost about two round trips. A per-round-trip latency
    // shows here as a doubling; anything worse means the second trip is paying
    // something the first one did not.
    assert!(
        suspend <= MAX_P50_US.saturating_mul(2),
        "{label}: `suspend_process/1` + `resume_process/1` on a sibling took {suspend} us at p50 \
         against a single `process_info` round trip's {info} us. These are two coordination round \
         trips, so they should cost about twice one.{guidance}\n{}",
        run.text
    );
}

#[test]
fn dream_sibling_process_info_costs_one_round_trip() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("sibling-process-info-latency");
    let erlc = otp_root.join("bin").join("erlc");
    compile(&erlc, &dir, "dream_sibling_pi_probe", PROBE_SRC);

    // The oracle establishes that the probe asks something a correct engine
    // answers cheaply, so a failure below is DREAM's rather than the probe's or
    // the host's.
    let oracle = run_bounded(erl_command(
        otp_root.join("bin").join("erl"),
        false,
        &otp_root,
        &dir,
    ));
    assert_sibling_introspection_is_a_round_trip(
        "the OTP oracle",
        &oracle,
        " The probe or the host is being measured, not the VM.",
    );

    let dream = run_bounded(erl_command(support::dream_bin(), true, &otp_root, &dir));
    assert_sibling_introspection_is_a_round_trip(
        "DREAM",
        &dream,
        " A cross-scheduler introspection reply arrives on the requester's scheduler inbox and is \
         applied by `drain_scheduler_inbox`, which runs AFTER that slot's \
         `resume_completed_traps`. The slot must therefore re-poll trap completions when the \
         drain applied anything, or the resolved trap waits for a later slot that an idle \
         scheduler has no reason to run.",
    );

    // Print both engines' rows on success too: the numbers are what show a
    // future reader the run had the scheduler spread it needed.
    eprintln!(
        "OTP oracle:\n{}\nDREAM:\n{}",
        oracle.text.trim(),
        dream.text.trim()
    );
}
