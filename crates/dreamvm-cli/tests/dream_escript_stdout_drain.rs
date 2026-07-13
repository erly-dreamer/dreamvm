//! Regression: a `dreamvm escript` run must emit ALL of its stdout before the VM
//! exits, at ANY scheduler count (`+S N`, N >= 1) and via EITHER exit route
//! (`halt/0,1`, `init:stop/0`).
//!
//! ## The bug (#128 -- escript stdout exit-drain truncation)
//!
//! A scripted escript run prints through the headless `dreamvm_user_io`
//! io-server (the `-noshell` `standard_io` group leader). The escript's `main/1`
//! process `io:format`s by sending `{io_request, ...}` to the io-server and
//! trapping for `{io_reply, ...}`; the io-server writes the bytes to the OS
//! stdout fd and replies.
//!
//! At `+S N` (N > 1) the `main/1` producer and the io-server can land on
//! different scheduler threads (steal-on-idle moves the producer to a sibling
//! partway through a long output run while the io-server stays put). Before the
//! cross-scheduler io_request/io_reply routing fix, the request could not reach
//! the sibling-owned io-server's mailbox and was silently dropped; the
//! producer's trap resolved via the monitor DOWN and it proceeded to `halt`
//! WITHOUT the write. Because the steal happens mid-run, the FIRST chunk of
//! lines (produced while co-scheduled) reached stdout byte-for-byte and only the
//! TRAILING lines (produced after the steal) were LOST -- the "all-correct-
//! then-cut-off" signature this test's per-line assertion pins.
//!
//! `dream_eval_multi_scheduler_stdout_drain` locks the same drain for the
//! `erl -noshell -eval '..., halt(0)'` launcher. This test is the ESCRIPT
//! launcher's own lock: escript reaches the VM through a distinct front end
//! (`-run escript start` consuming OTP's `escript.beam`) and its `main/1` runs
//! on the escript-spawned process, a different exit route than `-eval`. A
//! regression that reintroduced the drop on the escript path -- or a new
//! scheduler change that broke it only there -- would slip past the `-eval`
//! test.
//!
//! ## What this asserts
//!
//! A self-contained escript (no OTP fixture needed -- pure `io:format` +
//! `lists:seq`) prints `N` distinctively-numbered lines then exits. Across many
//! iterations, at `+S 1`, `+S 4`, and `+S 8`, and for both the `halt(0)` and
//! `init:stop()` exit routes, EVERY line reaches stdout on EVERY run -- and,
//! crucially, the FIRST and LAST numbered lines are present, so a trailing
//! truncation (not just a total loss) fails loudly.
//!
//! The line count is deliberately large: the producer steal that triggered #128
//! only fires once the output run is long enough to cross an idle-steal
//! boundary. A handful of lines would co-schedule and pass even on the buggy
//! build; `N_LINES` forces the mid-run migration that made the trailing lines
//! race the exit.

use std::io::Write as _;
use std::path::PathBuf;
use std::process::Command;

/// Lines the escript prints. Large enough that the `main/1` producer crosses an
/// idle-steal boundary mid-run at `+S N > 1` -- the condition that made #128's
/// trailing lines race the VM exit. A short run co-schedules and would pass even
/// on the buggy build.
const N_LINES: usize = 500;

/// Iterations per (scheduler count, exit route). The drop was intermittent
/// (a race on the producer steal), so repeats give it room to fire rather than
/// flaking green on a single lucky run. Each run is a sub-second escript boot.
const ITERATIONS: usize = 8;

/// How the escript terminates after printing -- both routes default to
/// flush=true in OTP and must drain identically in DREAM.
#[derive(Clone, Copy)]
enum ExitRoute {
    /// `halt(0)` -- `erlang:halt/1`, the escript-idiomatic terminator.
    Halt,
    /// `init:stop()` -- the orderly-shutdown terminator; also flush=true.
    InitStop,
}

impl ExitRoute {
    fn erl_call(self) -> &'static str {
        match self {
            ExitRoute::Halt => "halt(0)",
            ExitRoute::InitStop => "init:stop()",
        }
    }

    fn label(self) -> &'static str {
        match self {
            ExitRoute::Halt => "halt(0)",
            ExitRoute::InitStop => "init:stop()",
        }
    }
}

fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(
        bin.exists(),
        "CARGO_BIN_EXE_dreamvm does not exist: {}",
        bin.display()
    );
    bin
}

/// The distinctive line for index `i` (1-based), zero-padded so lexical and
/// numeric order agree and a truncation is unambiguous in the failure message.
fn expected_line(i: usize) -> String {
    format!("DRAIN-{i:06}")
}

/// Write a self-contained escript that prints `N_LINES` numbered lines through
/// `standard_io` (the headless io-server round-trip) then exits via `route`,
/// booting at `+S scheduler_count`. Returns the script path (kept alive by the
/// caller's `TempDir`).
fn write_escript(dir: &std::path::Path, scheduler_count: usize, route: ExitRoute) -> PathBuf {
    let path = dir.join(format!(
        "drain_{}_{scheduler_count}.escript",
        match route {
            ExitRoute::Halt => "halt",
            ExitRoute::InitStop => "initstop",
        }
    ));
    // `%%! -noshell +S N` is how an escript hands emulator flags to the VM
    // (mirroring `escript.c::append_shebang_args`); the scheduler count MUST
    // arrive this way, not on the `dreamvm escript` argv, which escript reads as
    // script arguments.
    let src = format!(
        "#!/usr/bin/env escript\n\
         %%! -noshell +S {scheduler_count}\n\
         main(_) ->\n\
         \x20   lists:foreach(fun(N) -> io:format(\"DRAIN-~6..0w~n\", [N]) end,\n\
         \x20                 lists:seq(1, {N_LINES})),\n\
         \x20   {}.\n",
        route.erl_call()
    );
    let mut f = std::fs::File::create(&path).expect("create escript");
    f.write_all(src.as_bytes()).expect("write escript");
    path
}

/// Run `dreamvm escript <script>` once and return its `DRAIN-*` stdout lines in
/// order.
fn run_escript(script: &std::path::Path) -> (bool, Vec<String>) {
    let out = Command::new(dream_bin())
        .arg("escript")
        .arg(script)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn dreamvm escript");
    let lines = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| l.starts_with("DRAIN-"))
        .map(str::to_string)
        .collect();
    (out.status.success(), lines)
}

/// Assert every line drains on every iteration for the given scheduler count and
/// exit route.
fn assert_drains(scheduler_count: usize, route: ExitRoute) {
    let dir = tempfile::tempdir().expect("mkdir escript tempdir");
    let script = write_escript(dir.path(), scheduler_count, route);

    for iter in 0..ITERATIONS {
        let (ok, lines) = run_escript(&script);
        assert!(
            ok,
            "dreamvm escript exited non-zero (+S {scheduler_count}, {}, iter {iter})",
            route.label()
        );
        // The teeth: exact count AND first/last present. A trailing truncation
        // (#128) keeps the first lines byte-identical and drops the tail, so the
        // count and the last-line check are what catch it; the first-line check
        // guards against the inverse (a total-loss regression).
        assert_eq!(
            lines.len(),
            N_LINES,
            "stdout TRUNCATED: emitted {}/{N_LINES} lines (+S {scheduler_count}, {}, iter {iter}); \
             first={:?} last={:?} -- all-correct-then-cut-off is the #128 exit-drain race",
            lines.len(),
            route.label(),
            lines.first(),
            lines.last(),
        );
        assert_eq!(
            lines.first().map(String::as_str),
            Some(expected_line(1).as_str()),
            "first line wrong (+S {scheduler_count}, {}, iter {iter})",
            route.label()
        );
        assert_eq!(
            lines.last().map(String::as_str),
            Some(expected_line(N_LINES).as_str()),
            "LAST line missing/wrong (+S {scheduler_count}, {}, iter {iter}) -- the trailing \
             lines lost to the exit-drain race",
            route.label()
        );
    }
}

#[test]
fn escript_stdout_drains_at_single_scheduler_halt() {
    // The N=1 baseline: producer and io-server share the one boot pump, so
    // ordering alone drains. Must stay green (no boot-path ordering regression).
    assert_drains(1, ExitRoute::Halt);
}

#[test]
fn escript_stdout_drains_at_four_schedulers_halt() {
    // +S 4: the producer can be stolen onto a sibling mid-run -- the multi-
    // scheduler case #128 lost the trailing output on.
    assert_drains(4, ExitRoute::Halt);
}

#[test]
fn escript_stdout_drains_at_eight_schedulers_halt() {
    // +S 8: the highest fan-out here; the producer steal is most likely to fire.
    assert_drains(8, ExitRoute::Halt);
}

#[test]
fn escript_stdout_drains_at_eight_schedulers_init_stop() {
    // `init:stop()` is the orderly-shutdown exit route (also flush=true in OTP).
    // It must drain the io-server queue identically to `halt(0)`.
    assert_drains(8, ExitRoute::InitStop);
}
