//! Differential: a code-server query on an otherwise-idle VM answers at
//! event latency, not at poll latency, DREAM vs the pinned OTP 29.
//!
//! ## The defect this pins
//!
//! A process that calls `code:which/1` or `code:ensure_loaded/1` parks
//! `TrapWaiting` while a blocking worker prepares the answer. When it is the
//! only runnable work, the boot driver's idle loop decides how long to wait.
//! That loop used to check `has_cross_sched_outbox()` *before* it checked for
//! local traps, and take the 10 ms cross-scheduler poll interval. The check is
//! a static capability -- true on any multi-scheduler VM -- not evidence that a
//! sibling is computing, so it applied to every idle trap.
//!
//! The interval was unshortenable: it parked with `thread::park_timeout`, and
//! only the socket-delivery registry registers an `unpark` callback, so the
//! worker's completion had no way to end the wait early. Every code-server
//! round trip cost a full 10 ms, and `code:ensure_loaded/1` -- two round trips
//! -- cost 20 ms against OTP's ~5 microseconds. Measured: `code:which/1`
//! 10.26 ms/call, `code:ensure_loaded/1` 20.42 ms/call, both falling to 0.13
//! ms as soon as any process kept the run queue non-empty. That last number is
//! what identified it as a park rather than as work.
//!
//! ## Why it mattered beyond the microbenchmark
//!
//! Elixir calls `Code.ensure_compiled/2` from `Inspect.impl_for/1` on every
//! `inspect/1` whose protocol is not consolidated, which is every script run.
//! `base_test.exs` has one case that inspects inside a loop a few thousand
//! times; at 20 ms a call it ran past ExUnit's 60-second timeout. Under the
//! corpus harness's `trace: true` -- where `ExUnit.Runner.get_timeout/2`
//! returns `:infinity` unconditionally -- there was no timeout to catch it, so
//! the whole suite was lost and its 275 unreached cases recorded as
//! divergences. One latency constant, 275 entries that looked like parity gaps.
//!
//! ## What this test asserts, and what it deliberately does not
//!
//! It bounds the average cost of a fixed number of queries, plus the wall time
//! of the whole probe process as a hang detector. The per-query ceiling sits
//! two orders of magnitude above what either engine needs and a factor of
//! twenty below what the defect produced, so a regression to poll latency
//! fails it while ordinary throughput drift cannot. It is not a speed
//! comparison against OTP and must not be tightened into one; see
//! `CONTRIBUTING.md` on wall-clock evidence.

#[allow(unused_imports)]
use crate::support;

use support::{otp_root, tempdir};

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// How many queries the probe issues.
///
/// Large enough that poll latency is unmistakable (2,000 round trips at the
/// old 10 ms is 20 s, and `ensure_loaded` doubles that), small enough that a
/// healthy engine finishes in well under a second. The probe receives it as
/// its argument.
const QUERIES: usize = 2_000;

/// Wall bound for the pinned OTP leg, including VM boot. Flat: DREAM's build profile does not
/// touch it. Measured about 0.2 s in a debug build on an idle host.
const ORACLE_WALL: Duration = Duration::from_secs(10);

/// Base wall bound for the DREAM leg, including VM boot, scaled by
/// [`support::scaled`]. Measured about 2.7 s in a debug build on an idle host.
/// At the default scale (`DREAMVM_TIMEOUT_SCALE` unset) the bound is 90 s in a
/// debug build, and the two legs together stay under nextest's 180 s default
/// cap, so a hang reports as a failure naming the leg. A larger custom scale
/// can push the DREAM leg past that cap.
const DREAM_WALL_BASE: Duration = Duration::from_secs(9);

/// Print the elapsed microseconds for each query kind.
///
/// `code:which/1` is one round trip and `code:ensure_loaded/1` is two, so a
/// poll-latency regression shows up as a 1:2 ratio at the poll interval rather
/// than as two similar small numbers. Both target an ALREADY LOADED module:
/// the point is the round trip, not the loading.
const PROBE_SRC: &str = r#"-module(dream_codeq_probe).
-export([main/1]).

main(N) ->
    {module, lists} = code:ensure_loaded(lists),
    {WhichUs, Whichs} = timer:tc(fun () -> [code:which(lists) || _ <- lists:seq(1, N)] end),
    {EnsureUs, Ensures} = timer:tc(fun () -> [code:ensure_loaded(lists) || _ <- lists:seq(1, N)] end),
    [Path] = lists:usort(Whichs),
    true = is_list(Path) andalso filename:basename(Path) =:= "lists.beam",
    [{module, lists}] = lists:usort(Ensures),
    io:format("which_us -> ~p~n", [WhichUs]),
    io:format("ensure_us -> ~p~n", [EnsureUs]),
    io:format("done~n"),
    halt(0).
"#;

/// The microsecond total the probe printed on its single `<label> -> <N>` line.
fn micros(text: &str, label: &str) -> u64 {
    let values: Vec<&str> = text
        .lines()
        .filter_map(|line| line.trim().strip_prefix(label)?.strip_prefix(" -> "))
        .collect();
    match values.as_slice() {
        [value] => value.parse::<u64>().unwrap_or_else(|error| {
            panic!("`{label}` must carry a microsecond count ({error}):\n{text}")
        }),
        _ => panic!("the probe must print exactly one `{label} -> <N>` line:\n{text}"),
    }
}

fn erl_command(binary: PathBuf, dream: bool, otp_root: &Path, dir: &Path) -> Command {
    let mut command = Command::new(binary);
    if dream {
        command.arg("erl");
    }
    command
        .args(["-noshell", "-pa"])
        .arg(dir)
        .arg("-eval")
        .arg(format!("dream_codeq_probe:main({QUERIES})."))
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off");
    command
}

/// The per-query ceiling, in microseconds.
///
/// Two orders of magnitude above what either engine measures (OTP ~5 us,
/// DREAM ~5 us after the fix) and a factor of twenty below the 10,000 us the
/// defect produced. Nothing between those is a state either engine has ever been in,
/// which is what makes a wall-clock assertion legitimate here.
const CEILING_US_PER_QUERY: u64 = 500;

#[test]
fn dream_code_queries_answer_at_event_latency() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("code-query-latency");
    let erlc = otp_root.join("bin").join("erlc");
    support::erlc(&erlc, &dir, &[("dream_codeq_probe", PROBE_SRC)]);

    // The oracle establishes that the probe measures something both engines
    // can do quickly, so a failure below is DREAM's rather than the probe
    // asking for the impossible.
    let oracle = support::run_bounded(
        erl_command(otp_root.join("bin").join("erl"), false, &otp_root, &dir),
        ORACLE_WALL,
    );
    assert!(
        !oracle.timed_out && oracle.status.success(),
        "the OTP oracle must finish successfully (took {:?}):\n{}",
        oracle.elapsed,
        oracle.combined()
    );
    assert!(
        oracle.combined().lines().any(|line| line.trim() == "done"),
        "the OTP oracle must print its completion record:\n{}",
        oracle.combined()
    );
    for label in ["which_us", "ensure_us"] {
        let per_query = micros(&oracle.stdout, label) / QUERIES as u64;
        assert!(
            per_query <= CEILING_US_PER_QUERY,
            "the oracle itself exceeded the ceiling for {label} ({per_query} us/query); the \
             probe is measuring the host, not the VM"
        );
    }

    let dream_wall = support::scaled(DREAM_WALL_BASE);
    let dream = support::run_bounded(
        erl_command(support::dream_bin(), true, &otp_root, &dir),
        dream_wall,
    );
    assert!(
        !dream.timed_out && dream.status.success(),
        "DREAM must answer {QUERIES} code queries within its wall bound (took {:?}); a return \
         to poll latency fails either this bound or the per-query ceiling below:\n{}",
        dream.elapsed,
        dream.combined()
    );

    assert!(
        dream.combined().lines().any(|line| line.trim() == "done"),
        "DREAM must print its completion record:\n{}",
        dream.combined()
    );
    for label in ["which_us", "ensure_us"] {
        let per_query = micros(&dream.stdout, label) / QUERIES as u64;
        assert!(
            per_query <= CEILING_US_PER_QUERY,
            "`{label}` cost {per_query} us/query on DREAM, over the {CEILING_US_PER_QUERY} us \
             ceiling. A code-server round trip is an EVENT: the blocking worker pokes the \
             scheduler's notify when it replies. This many microseconds means something is \
             waiting out a poll interval instead -- check that the boot driver's idle loop still \
             parks for a local trap with `park_for_io`, and still checks for one before the \
             speculative cross-scheduler wait.\n{}",
            dream.combined()
        );
    }
}
