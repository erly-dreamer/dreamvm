//! Regression: `-eval` / `-noshell` must drain ALL pending stdout io before
//! the VM exits on `halt`, at ANY scheduler count (`+S N`, N >= 1).
//!
//! ## The bug (K-A chunk 5)
//!
//! A scripted run (`erl -noshell -eval '... halt(0)'`, `escript`) prints
//! through the headless `dreamvm_user_io` io-server (the `standard_io` group
//! leader). The producer process sends an `{io_request, ...}` to the io-server
//! and traps for the reply; the io-server writes the bytes to the OS stdout fd
//! and replies. At `+S 1` (the historical default) the single boot pump runs
//! the producer and the io-server on the same thread, so the io-server's write
//! drains by ordering before `halt` surfaces.
//!
//! At `+S N` (N > 1) the producer and the io-server can land on different
//! scheduler threads. When `halt` is called, the VM-global halt cell is
//! published and every scheduler winds toward `HaltRequested` at its next
//! quiescence. If the io-server's scheduler reaches quiescence with the
//! producer's `{io_request}` still in flight on the cross-scheduler inbox (not
//! yet folded into the io-server's mailbox), the halt surfaces BEFORE the
//! io-server runs its write -- the output is LOST. Empirically this lost the
//! ENTIRE scripted output ~half the time at `+S 8`.
//!
//! This is a standalone correctness bug for anyone running `dream +S N -eval`
//! today, and the hard prerequisite to flipping the default scheduler count to
//! N=CPU (keystone chunk 6, reverted because of exactly this race).
//!
//! ## What this asserts
//!
//! The same `-eval` payload, run many times at `+S 1`, `+S 4`, and `+S 8`,
//! reaches stdout IN FULL on EVERY iteration. The payload is printed via
//! `io:format/2` to `standard_io` -- the real io-server round-trip the failing
//! suites (mnesia / qlc / escript diffs) depend on -- so a drained run proves
//! the io-server flushed before exit.
//!
//! The multi-iteration loop is the non-vacuous teeth: a single run at `+S 8`
//! passes by luck often enough that one shot would flake green even on the
//! buggy build. Many iterations make the race fire reliably.

use std::path::PathBuf;
use std::process::Command;

/// The payload printed by the eval driver. Distinctive so a partial / racing
/// write is unambiguous in the assertion message.
const PAYLOAD: &str = "KEYSTONE_KA5_DRAIN_PAYLOAD_0123456789";

/// Iterations per scheduler count. The race is intermittent (~50% loss at
/// `+S 4`/`+S 8` on the buggy build), so a healthy margin of repeats catches
/// it without making the test slow (each run is a sub-second VM boot). At
/// ~50% per-run loss, 15 clean iterations leave a buggy build a ~0.5^15
/// (~30 ppm) chance of passing -- non-vacuous teeth.
const ITERATIONS: usize = 15;

fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm-cli"));
    assert!(
        bin.exists(),
        "CARGO_BIN_EXE_dreamvm-cli does not exist: {}",
        bin.display()
    );
    bin
}

/// Run `dream erl +S <n> -noshell -eval '<print payload>, halt(0)'` once and
/// return the captured stdout (trimmed of the trailing newline).
fn run_eval_at(scheduler_count: usize) -> String {
    let eval = format!("io:format(\"~s~n\", [\"{PAYLOAD}\"]), halt(0).");
    let out = Command::new(dream_bin())
        .arg("erl")
        .arg("+S")
        .arg(scheduler_count.to_string())
        .arg("-noshell")
        .arg("-eval")
        .arg(&eval)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn dream erl -eval");
    assert!(
        out.status.success(),
        "dream erl +S {scheduler_count} -eval exited non-zero: {:?}\nstderr:\n{}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim_end().to_string()
}

/// Assert the payload drains on every iteration at the given scheduler count.
fn assert_drains_at(scheduler_count: usize) {
    let mut losses = Vec::new();
    for i in 0..ITERATIONS {
        let got = run_eval_at(scheduler_count);
        if got != PAYLOAD {
            losses.push((i, got));
        }
    }
    assert!(
        losses.is_empty(),
        "stdout output LOST/truncated on {}/{} iterations at +S {} \
         (expected every run to print {:?}); first few losses: {:?}",
        losses.len(),
        ITERATIONS,
        scheduler_count,
        PAYLOAD,
        losses.iter().take(3).collect::<Vec<_>>(),
    );
}

#[test]
fn eval_stdout_drains_at_single_scheduler() {
    // The N=1 baseline: the historical default; must stay green (no ordering
    // regression on the boot path).
    assert_drains_at(1);
}

#[test]
fn eval_stdout_drains_at_four_schedulers() {
    // +S 4: the multi-scheduler case the failing escript-diff suites run at
    // once the N=CPU default flips. Loses output on the unfixed build.
    assert_drains_at(4);
}

#[test]
fn eval_stdout_drains_at_eight_schedulers() {
    // +S 8: the highest fan-out the assessment exercised; the race is most
    // reliable to reproduce here on the unfixed build.
    assert_drains_at(8);
}
