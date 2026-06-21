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
//! The full app-suite run is `#[ignore]`d so the default `cargo test` stays
//! fast and never boots a heavyweight in-process OTP application. Run it with
//! `cargo test -p dreamvm-cli --test dream_erlang_otp_application_diff -- \
//! --ignored`.
//!
//! Skipped when OTP 29.0.1 is not installed (CI without `mise install`).

use std::path::{Path, PathBuf};
use std::process::Command;

/// The `mise`-pinned OTP install root. `None` when not installed.
fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn otp_bin(otp_root: &Path, name: &str) -> PathBuf {
    otp_root.join("bin").join(name)
}

/// The DREAM binary under test, invoked as the `escript` subcommand.
fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm-cli"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm-cli missing: {bin:?}");
    bin
}

/// The committed gizmo fixture directory.
fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/gizmo")
}

fn tempdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    p.push(format!("dream-gizmo-{tag}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&p).expect("create tempdir");
    p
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

    let status = Command::new(otp_bin(otp_root, "erlc"))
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
    code: i32,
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
    let out = Command::new(otp_bin(otp_root, "escript"))
        .arg(script)
        .arg(ebin)
        .output()
        .expect("spawn OTP escript");
    Run {
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        code: out.status.code().unwrap_or(-1),
    }
}

fn run_dream(otp_root: &Path, script: &Path, ebin: &Path) -> Run {
    let out = Command::new(dream_bin())
        .arg("escript")
        .arg(script)
        .arg(ebin)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn dream escript");
    Run {
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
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

/// The whole gizmo OTP application, booted single-node, must behave identically
/// on DREAM and OTP-29: same env, same gen_* results, same restart shapes for
/// both one_for_one and rest_for_one, same clean shutdown.
#[test]
#[ignore = "heavy: boots a full OTP application; run with --ignored"]
fn dream_gizmo_otp_application_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dream_gizmo_otp_application_matches_otp requires mise OTP 29.0.1");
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
            "OTP 29.0.1 oracle drifted -- expected pinned line {pin:?} not in\n{otp_lines:#?}"
        );
    }

    assert_eq!(
        dream_lines, otp_lines,
        "DREAM diverged from OTP on the gizmo application drive:\n\
         dream={dream_lines:#?}\notp={otp_lines:#?}\n\
         (empty dream lines => the OTP application boot crashed under DREAM)"
    );
    assert_eq!(
        dream.code, otp.code,
        "exit code diverged: dream={} otp={}",
        dream.code, otp.code
    );
}
