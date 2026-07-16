//! A `dreamvm escript` run must drain stdout before the VM exits at every
//! scheduler count and through both `halt/1` and `init:stop/0`.
//!
//! A non-interactive escript writes through the `dreamvm_user_io` process that
//! owns `standard_io`. With multiple schedulers, the producer and I/O server can
//! run on different workers. Shutdown must not overtake an `io_request` that is
//! still moving between them. That race preserves an initial prefix and loses
//! trailing lines, so this test checks every numbered line rather than only the
//! exit status or first write.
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
//! A self-contained escript (no OTP fixture needed -- pure `io:format` +
//! `lists:seq`) prints `N` distinctively numbered lines and exits. Across many
//! iterations, at `+S 1`, `+S 4`, and `+S 8`, and for both the `halt(0)` and
//! `init:stop()` exit routes, every line must reach stdout.
//!
//! The line count is large enough for the producer to cross an idle-steal
//! boundary. A handful of lines can remain on one worker and miss the
//! cross-scheduler path entirely.

use std::io::Write as _;
use std::path::PathBuf;
use std::process::Command;

/// Lines the escript prints, enough to exercise mid-run worker migration.
const N_LINES: usize = 500;

/// Iterations per scheduler count and exit route. The timing-sensitive failure
/// is not guaranteed to appear in one run.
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
/// `standard_io` (the non-interactive I/O-server round trip) then exits via `route`,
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
        // Check the exact count and both ends. A trailing truncation keeps the
        // first lines intact, while a total loss removes both.
        assert_eq!(
            lines.len(),
            N_LINES,
            "stdout truncated: emitted {}/{N_LINES} lines (+S {scheduler_count}, {}, iter {iter}); \
             first={:?} last={:?}",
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
            "last line missing or wrong (+S {scheduler_count}, {}, iter {iter}) -- the trailing \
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
    // +S 4: the producer can move to a sibling worker mid-run.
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
