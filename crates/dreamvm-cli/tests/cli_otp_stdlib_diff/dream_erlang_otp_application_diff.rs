//! End-to-end differential test for a realistic ERLANG/OTP application run as a
//! single-node release-boot on DREAM vs OTP-29 (ADR 0008, ADR 0012: DREAM runs
//! OTP's real application_controller + supervisor + gen_* behaviours).
//!
//! ## Why this lane exists
//!
//! The prior end-to-end integration fixtures (`otp_zoo`, fleet, telemock) are
//! Elixir mix apps. This lane exercises the *Erlang*/rebar3 OTP-application
//! consumer surface instead: a `.app.src` resource file, an `application`
//! behaviour with a `mod` callback, a supervision tree mixing `one_for_one`
//! and a nested `rest_for_one` supervisor, and the three core gen_* behaviours
//! (`gen_server`, `gen_statem`, `gen_event`) -- all driven through OTP's own
//! boot machinery via `application:ensure_all_started/1`.
//!
//! The committed app (`tests/fixtures/gizmo`) is the integration fixture. In
//! one running system it stresses:
//!   - an `application` `mod` callback (`gizmo_app:start/2,stop/1`),
//!   - a top `one_for_one` supervisor over a `gen_server`, `gen_statem`,
//!     `gen_event` manager, and a nested `rest_for_one` supervisor,
//!   - ETS (a public named table), `persistent_term` (a config snapshot), and
//!     `counters` (a metrics array),
//!   - the app's own `{env, [...]}` proplist read back via
//!     `application:get_env/2,3`,
//!   - supervised-child crashes asserting BOTH restart strategies' shapes
//!     (one_for_one isolates; rest_for_one cascades to later siblings only),
//!   - a clean `application:stop/1`.
//!
//! ## Method (differential, not golden)
//!
//! The driver escript (`gizmo_drive.escript`) prints every load-bearing
//! observation as a `RES:key=term` line. The SAME committed `.beam`/`.app`
//! fixtures -- compiled once with OTP's `erlc` into a tempdir `ebin` -- run
//! through OTP-29's `escript` and DREAM's `escript`, and the `RES:` lines must
//! match byte-for-byte. OTP is the oracle: if OTP shifts, the expected lines
//! shift with it. A handful of headline lines are also pinned literally so a
//! DREAM binary that crashed mid-boot (and produced NO lines) reds against the
//! pinned expectation rather than silently passing an empty-vs-empty compare.
//!
//! ## Gating
//!
//! The app-suite runs in ordinary workspace nextest. For a focused replay, use
//! `cargo nextest run -p dreamvm-cli --test dream_erlang_otp_application_diff`.
//!
//! Skipped when the pinned OTP toolchain is unavailable.

#[allow(unused_imports)]
use crate::support;

use support::{TempDir, otp_root};

use std::path::{Path, PathBuf};
use std::process::Command;

/// The committed gizmo fixture directory.
fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/gizmo")
}

fn tempdir(tag: &str) -> TempDir {
    support::tempdir(&format!("gizmo-{tag}"))
}

/// Compile the committed gizmo `src/*.erl` with OTP's `erlc` into `<dir>/ebin`,
/// and stage the `.app` resource (what `rebar3` does for an `.app.src` with no
/// templated keys). Returns the ebin path. Both VMs load these identical
/// OTP-compiled beams, so any divergence is in the VM, not the bytecode.
fn compile_gizmo(otp_root: &Path, dir: &Path) -> PathBuf {
    let src = fixture_dir().join("src");
    let ebin = dir.join("ebin");
    std::fs::create_dir_all(&ebin).expect("create ebin");

    let mut erls: Vec<PathBuf> = std::fs::read_dir(&src)
        .expect("read gizmo src")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "erl"))
        .collect();
    erls.sort();
    assert!(!erls.is_empty(), "no .erl sources in {src:?}");

    let status = Command::new(support::tool_bin(otp_root, "erlc"))
        .arg("-o")
        .arg(&ebin)
        .args(&erls)
        .status()
        .expect("spawn OTP erlc");
    assert!(status.success(), "OTP erlc failed for gizmo sources");

    // Stage the .app resource: gizmo.app.src has no templated keys, so a
    // straight copy is what rebar3 emits.
    std::fs::copy(src.join("gizmo.app.src"), ebin.join("gizmo.app")).expect("stage gizmo.app");
    ebin
}

struct Run {
    stdout: String,
    stderr: String,
    code: i32,
}

impl Run {
    /// Captured output for a failure message: stdout, then stderr when the
    /// child wrote any, so a crashed boot's diagnostics stay attached to the
    /// comparison that failed.
    fn report(&self) -> String {
        if self.stderr.trim().is_empty() {
            self.stdout.clone()
        } else {
            format!("{}\n--- stderr ---\n{}", self.stdout, self.stderr)
        }
    }
}

/// Collect the diffable `RES:` lines from a run's stdout, in order.
fn result_lines(run: &Run) -> Vec<String> {
    run.stdout
        .lines()
        .filter(|l| l.starts_with("RES:"))
        .map(str::to_owned)
        .collect()
}

fn run_otp(otp_root: &Path, script: &Path, ebin: &Path) -> Run {
    let out = Command::new(support::tool_bin(otp_root, "escript"))
        .arg(script)
        .arg(ebin)
        .output()
        .expect("spawn OTP escript");
    Run {
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        code: out.status.code().unwrap_or(-1),
    }
}

fn run_dream(otp_root: &Path, script: &Path, ebin: &Path) -> Run {
    let out = Command::new(support::dream_bin())
        .arg("escript")
        .arg(script)
        .arg(ebin)
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn dreamvm escript");
    Run {
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        code: out.status.code().unwrap_or(-1),
    }
}

/// Headline `RES:` lines pinned literally. These are the contract the lane
/// guards: app boot, env reads, the gen_* drive results, BOTH restart-strategy
/// shapes, and clean shutdown. The full set is diffed too; pinning the headline
/// subset makes a no-output boot crash red loudly (empty != pinned).
const PINNED: &[&str] = &[
    "RES:app_started=true",
    "RES:env_greeting={ok,\"smeg\"}",
    "RES:env_max_widgets={ok,42}",
    "RES:env_flags={ok,[warp,stasis]}",
    "RES:env_default=fallback",
    "RES:widget_a={ok,1}",
    "RES:widget_count=3",
    "RES:metric_widgets=3",
    "RES:ets_widget_b=[{widget_b,2}]",
    "RES:event_tally=3",
    "RES:statem_final={idle,1}",
    "RES:server_restarted=true",
    "RES:statem_survived={idle,1}",
    "RES:server_count_after_restart=0",
    "RES:rest_for_one_alpha_bumped=true",
    "RES:rest_for_one_beta_bumped=true",
    "RES:crash_beta_alpha_steady=true",
    "RES:crash_beta_beta_bumped=true",
    "RES:alpha_pid_steady=true",
    "RES:app_stop=ok",
    "RES:config_erased=erased",
];

/// The gizmo driver's `RES:` keys in emit order, so a dropped, renamed, or
/// reordered observation fails the lane even though two engines running the
/// same edited driver would still emit equal transcripts.
const EMIT_TAGS: [&str; 32] = [
    "app_started",
    "env_greeting",
    "env_max_widgets",
    "env_flags",
    "env_default",
    "config_greeting",
    "config_max",
    "widget_a",
    "widget_b",
    "widget_c",
    "widget_count",
    "metric_widgets",
    "ets_widget_b",
    "event_tally",
    "statem_initial",
    "statem_activate",
    "statem_active",
    "statem_quiesce",
    "statem_final",
    "server_restarted",
    "statem_survived",
    "server_count_after_restart",
    "worker_gens_initial",
    "rest_for_one_alpha_bumped",
    "rest_for_one_beta_bumped",
    "rest_for_one_beta_new_pid",
    "crash_beta_alpha_steady",
    "crash_beta_beta_bumped",
    "alpha_pid_steady",
    "app_stop",
    "app_unloaded",
    "config_erased",
];

/// The whole gizmo OTP application, booted single-node, must behave identically
/// on DREAM and OTP-29: same env, same gen_* results, same restart shapes for
/// both one_for_one and rest_for_one, same clean shutdown.
#[test]
fn dream_gizmo_otp_application_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("app");
    let ebin = compile_gizmo(&otp_root, &dir);
    let script = fixture_dir().join("gizmo_drive.escript");

    let otp = run_otp(&otp_root, &script, &ebin);
    let dream = run_dream(&otp_root, &script, &ebin);
    let otp_lines = result_lines(&otp);
    let dream_lines = result_lines(&dream);

    // OTP is the oracle, but pin the headline lines so an OTP drift is loud and
    // a no-output DREAM boot crash cannot pass.
    for pin in PINNED {
        assert!(
            otp_lines.iter().any(|l| l == pin),
            "The pinned OTP oracle drifted: expected pinned line {pin:?} not in\n{otp_lines:#?}\nOTP full output:\n{}",
            otp.report()
        );
    }
    let otp_tags: Vec<&str> = otp_lines
        .iter()
        .filter_map(|line| {
            line.strip_prefix("RES:")
                .map(|rest| rest.split('=').next().expect("RES key"))
        })
        .collect();
    assert_eq!(
        otp_tags,
        EMIT_TAGS,
        "the gizmo driver's emitted tag inventory drifted:\n{}",
        otp.report()
    );

    assert_eq!(
        dream_lines,
        otp_lines,
        "DREAM diverged from OTP on the gizmo application drive:\n\
         dream={dream_lines:#?}\notp={otp_lines:#?}\n\
         (empty dream lines => the OTP application boot crashed under DREAM)\n\
         === DREAM full output ===\n{}\n=== OTP full output ===\n{}",
        dream.report(),
        otp.report()
    );
    assert_eq!(
        dream.code,
        otp.code,
        "exit code diverged: dream={} otp={}\n=== DREAM ===\n{}\n=== OTP ===\n{}",
        dream.code,
        otp.code,
        dream.report(),
        otp.report()
    );
}
