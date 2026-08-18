//! Differential: the hard-purge KILL phase, reached through both purge entry
//! points, DREAM vs the pinned OTP 29.
//!
//! ## The defect this pins
//!
//! A hard purge only reaches its kill phase when some process still holds a
//! live frame in the old generation. DREAM answers that phase in bounded victim
//! batches and re-parks the purging process between them. That re-park is
//! returned from the slot PROLOGUE, before the dispatch loop's park arms run,
//! and it did not save the process's current module. `Dispatcher::new` TAKES
//! `dispatch_module` into `cur_module` at slot entry, so the next slot found the
//! field empty and resolved the resume instruction pointer against the
//! process's ENTRY module instead of the module the purge call actually sits in.
//!
//! Two coinciding modules hide it completely, which is why `code:purge/1`
//! invoked from the caller's own module always looked healthy.
//! `erlang:purge_module/1` never coincides: its call site is in preloaded
//! `erlang` (`erlang.erl`'s `purge_module/1` reaching `erts_code_purger`), so
//! the resume landed at an instruction pointer with no instruction behind it and
//! the scheduler aborted the whole VM with `InstructionPointerOutOfRange`. The
//! abort names the mechanism directly: `dispatch_module=None
//! entry_module=Some(...)`.
//!
//! OTP authority: `erts_purge_module` and the purge sequence in
//! `erts/emulator/beam/beam_bif_load.c`. Both entry points converge on the same
//! orchestration there, so a divergence between them is DREAM's own.
//!
//! ## What is compared
//!
//! Both engines run the same probe: park victims inside
//! `purge_live_frame:park/0`, `code:delete/1` the module so those frames become
//! old code, assert with `erlang:check_process_code/2` that a victim really is
//! an old-code holder (otherwise both engines would agree on a purge that had
//! nothing to kill), then purge and report the purge's return value and whether
//! the victims died.
//!
//! Three arms. `erlang:purge_module/1` is the one that aborted.
//! `code:purge/1` rides along so a future change cannot fix one by breaking the
//! other. A twelve-holder arm crosses OTP's ten-outstanding-kill bound, so the
//! kill phase needs more than one batch and the re-park is taken repeatedly.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

mod support;

use support::{dream_bin, otp_root, tool_bin};

struct Run {
    stdout: String,
    stderr: String,
    code: i32,
    timed_out: bool,
}

fn run_bounded(mut cmd: Command, wall: Duration) -> Run {
    let start = Instant::now();
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn bounded command");

    let mut timed_out = false;
    loop {
        match child.try_wait().expect("poll bounded command") {
            Some(_) => break,
            None if start.elapsed() >= wall => {
                let _ = child.kill();
                timed_out = true;
                break;
            }
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    }

    let out = child.wait_with_output().expect("collect bounded command");
    Run {
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        code: out.status.code().unwrap_or(-1),
        timed_out,
    }
}

/// Park `holders` victims in the fixture, delete the module, then purge it.
///
/// `purge_call` is spliced in so every arm shares one probe body and differs
/// only in which BIF reaches the orchestrator. The `sleep` after the spawns lets
/// the victims actually enter `park/0`; the one after the purge lets the
/// untrappable kills be reaped before liveness is sampled. The
/// `check_process_code` assertion in between fails the probe loudly if the
/// victims never became old-code holders.
fn probe_eval(dir: &Path, holders: usize, purge_call: &str) -> String {
    format!(
        "true = code:add_patha(\"{dir}\"), \
         {{module, purge_live_frame}} = code:ensure_loaded(purge_live_frame), \
         Vs = [spawn(purge_live_frame, park, []) || _ <- lists:seq(1, {holders})], \
         timer:sleep(300), \
         true = code:delete(purge_live_frame), \
         [true = erlang:check_process_code(V, purge_live_frame) || V <- Vs], \
         Purged = {purge_call}, \
         timer:sleep(300), \
         io:format(\"RESULT: purged=~p alive=~p~n\", \
                   [Purged, length([V || V <- Vs, erlang:is_process_alive(V)])]), \
         halt().",
        dir = dir.to_string_lossy(),
    )
}

fn result_line(stdout: &str) -> Option<&str> {
    stdout
        .lines()
        .find(|l| l.trim_start().starts_with("RESULT:"))
}

/// Run one probe on both engines and assert DREAM reproduces OTP's line.
fn assert_purge_arm_matches_otp(
    otp_root: &Path,
    dir: &Path,
    arm: &str,
    holders: usize,
    purge_call: &str,
) {
    let eval = probe_eval(dir, holders, purge_call);

    let mut sys = Command::new(tool_bin(otp_root, "erl"));
    sys.arg("-noshell").arg("-eval").arg(&eval);
    let reference = run_bounded(sys, Duration::from_secs(30));
    assert!(
        !reference.timed_out,
        "{arm}: OTP erl timed out; stderr:\n{}",
        reference.stderr
    );
    assert_eq!(
        reference.code, 0,
        "{arm}: OTP erl stderr:\n{}",
        reference.stderr
    );
    let ref_line = result_line(&reference.stdout).unwrap_or_else(|| {
        panic!("{arm}: no RESULT line in OTP stdout:\n{}", reference.stdout);
    });
    // Pin the reference text as well as comparing to it, so a probe that
    // silently stopped producing victims cannot read as agreement.
    assert_eq!(
        ref_line, "RESULT: purged=true alive=0",
        "{arm}: unexpected OTP hard-purge contract"
    );

    let mut dream = Command::new(dream_bin());
    dream
        .arg("erl")
        .arg("-noshell")
        .arg("-eval")
        .arg(&eval)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off");
    let actual = run_bounded(dream, Duration::from_secs(60));
    assert!(
        !actual.timed_out,
        "{arm}: DREAM hung in the hard-purge kill phase; stdout:\n{}\nstderr:\n{}",
        actual.stdout, actual.stderr
    );
    // A lost `dispatch_module` surfaces here as a scheduler abort rather than a
    // wrong answer, so the exit status carries as much signal as the line does.
    assert_eq!(
        actual.code, 0,
        "{arm}: dreamvm erl exited non-zero, which is what a resume against the \
         wrong module looks like; stdout:\n{}\nstderr:\n{}",
        actual.stdout, actual.stderr
    );

    let dream_line = result_line(&actual.stdout).unwrap_or_else(|| {
        panic!("{arm}: no RESULT line in DREAM stdout:\n{}", actual.stdout);
    });
    assert_eq!(
        dream_line, ref_line,
        "{arm}: DREAM hard-purge kill phase diverged from OTP.\n\
         --- OTP ---\n{}\n--- DREAM ---\n{}",
        reference.stdout, actual.stdout
    );
}

#[test]
fn purge_module_kill_phase_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let fixture = dreamvm_test_fixtures::fixture_path("purge_live_frame");
    let dir = fixture
        .parent()
        .expect("purge_live_frame fixture must have a parent");

    // The regressed arm: the call site lives in preloaded `erlang`, so a resume
    // that falls back to the caller's entry module lands out of range.
    assert_purge_arm_matches_otp(
        &otp_root,
        dir,
        "erlang:purge_module/1",
        1,
        "erlang:purge_module(purge_live_frame)",
    );

    // Twelve holders cross OTP's ten-outstanding-kill bound, so the kill phase
    // takes more than one batch and the prologue re-park runs repeatedly.
    assert_purge_arm_matches_otp(
        &otp_root,
        dir,
        "erlang:purge_module/1 (12 holders)",
        12,
        "erlang:purge_module(purge_live_frame)",
    );

    // The arm that kept working by coincidence, held so it stays honest.
    assert_purge_arm_matches_otp(
        &otp_root,
        dir,
        "code:purge/1",
        1,
        "code:purge(purge_live_frame)",
    );
}
