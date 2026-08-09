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
//! It bounds the WALL TIME of a fixed number of queries, which is a hang
//! detector in the shape of the corpus tier's `budget_secs` rather than a
//! performance assertion: the bound sits orders of magnitude above what either
//! engine needs and orders of magnitude below what the defect produced. A
//! regression to poll latency fails it by a factor of hundreds; ordinary
//! throughput drift cannot. It is not a speed comparison against OTP and must
//! not be tightened into one -- see `docs/stewardship/test-discipline.md` on
//! wall-clock evidence.

mod support;

use support::{otp_root, tempdir};

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// How many queries the probe issues.
///
/// Large enough that poll latency is unmistakable (2,000 round trips at the
/// old 10 ms is 20 s, and `ensure_loaded` doubles that), small enough that a
/// healthy engine finishes in well under a second.
const QUERIES: usize = 2_000;

/// Wall bound for the whole probe process, including VM boot.
///
/// Boot dominates it: the probe's own work is milliseconds on a healthy
/// engine. The defect needed 40+ s for the query loop alone, so this separates
/// the two cleanly without being sensitive to host load.
const WALL: Duration = Duration::from_secs(90);

/// Print the elapsed microseconds for each query kind.
///
/// `code:which/1` is one round trip and `code:ensure_loaded/1` is two, so a
/// poll-latency regression shows up as a 1:2 ratio at the poll interval rather
/// than as two similar small numbers. Both target an ALREADY LOADED module:
/// the point is the round trip, not the loading.
const PROBE_SRC: &str = r#"-module(dream_codeq_probe).
-export([main/0]).

main() ->
    {module, lists} = code:ensure_loaded(lists),
    N = 2000,
    {WhichUs, _} = timer:tc(fun () -> [code:which(lists) || _ <- lists:seq(1, N)] end),
    {EnsureUs, _} = timer:tc(fun () -> [code:ensure_loaded(lists) || _ <- lists:seq(1, N)] end),
    io:format("which_us -> ~p~n", [WhichUs]),
    io:format("ensure_us-> ~p~n", [EnsureUs]),
    io:format("done~n"),
    halt(0).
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

/// The microsecond total the probe printed for one line prefix.
fn micros(text: &str, prefix: &str) -> u64 {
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
        .args(["-eval", "dream_codeq_probe:main()."])
        .env("DREAM_OTP_ROOT", otp_root)
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off");
    command
}

/// The per-query ceiling, in microseconds.
///
/// Two orders of magnitude above what either engine measures (OTP ~5 us,
/// DREAM ~5 us after the fix) and two orders below the 10,000 us the defect
/// produced. Nothing between those is a state either engine has ever been in,
/// which is what makes a wall-clock assertion legitimate here.
const CEILING_US_PER_QUERY: u64 = 500;

#[test]
fn dream_code_queries_answer_at_event_latency() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("code-query-latency");
    let erlc = otp_root.join("bin").join("erlc");
    compile(&erlc, &dir, "dream_codeq_probe", PROBE_SRC);

    // The oracle establishes that the probe measures something both engines
    // can do quickly, so a failure below is DREAM's rather than the probe
    // asking for the impossible.
    let oracle = run_bounded(erl_command(
        otp_root.join("bin").join("erl"),
        false,
        &otp_root,
        &dir,
    ));
    assert!(
        !oracle.timed_out,
        "the OTP oracle must not hang (took {:?}):\n{}",
        oracle.elapsed, oracle.text
    );
    for prefix in ["which_us", "ensure_us"] {
        let per_query = micros(&oracle.text, prefix) / QUERIES as u64;
        assert!(
            per_query <= CEILING_US_PER_QUERY,
            "the oracle itself exceeded the ceiling for {prefix} ({per_query} us/query); the \
             probe is measuring the host, not the VM"
        );
    }

    let dream = run_bounded(erl_command(support::dream_bin(), true, &otp_root, &dir));
    assert!(
        !dream.timed_out,
        "DREAM must answer {QUERIES} code queries within {WALL:?}; a return to poll latency \
         shows up here first (took {:?}):\n{}",
        dream.elapsed, dream.text
    );

    for prefix in ["which_us", "ensure_us"] {
        let per_query = micros(&dream.text, prefix) / QUERIES as u64;
        assert!(
            per_query <= CEILING_US_PER_QUERY,
            "`{prefix}` cost {per_query} us/query on DREAM, over the {CEILING_US_PER_QUERY} us \
             ceiling. A code-server round trip is an EVENT: the blocking worker pokes the \
             scheduler's notify when it replies. This many microseconds means something is \
             waiting out a poll interval instead -- check that the boot driver's idle loop still \
             parks for a local trap with `park_for_io`, and still checks for one before the \
             speculative cross-scheduler wait.\n{}",
            dream.text
        );
    }
}
