//! End-to-end differential test for the `application` start-type *node-down*
//! observable: when a `permanent` (or `transient`-abnormal) application's top
//! process exits and the OTP `application_controller` decides the node must
//! terminate, the OS exit code of the `dream escript` subprocess must match
//! OTP-29's own `escript` (ADR 0008, ADR 0012: DREAM runs OTP's real AC).
//!
//! ## What this closes (and why the in-process crash matrix is not enough)
//!
//! `crates/dreamvm/tests/application_deep_conformance.rs::application_crash_matrix_matches_otp`
//! drives the start-type x exit-reason matrix on an in-process scheduler and
//! asserts the *node-down boolean* (did the AC return `NodeTerminated`). That is
//! the BEAM-level decision, and it matches OTP. It does NOT cover the *OS-level*
//! observable that scripts, CI, systemd, k8s liveness probes, and `heart` all
//! key on: the process **exit code**.
//!
//! OTP's contract: when the kernel pid (`application_controller`) terminates
//! abnormally because a non-`temporary` app crashed, the emulator halts with OS
//! exit code **1** (the "Kernel pid terminated" path). DREAM must produce the
//! same code from a real `dream escript` subprocess, not the generic
//! boot-load-error code.
//!
//! ## OTP source
//!
//! - `kernel/src/application_controller.erl::handle_info({'EXIT',...})` (line
//!   ~1230): a non-`temporary` app whose master exits abnormally yields
//!   `{stop, to_string({application_terminated, App, Reason}), _}`, terminating
//!   the AC gen_server (the registered `kernel` pid).
//! - `erts`: a kernel-pid abnormal termination halts the emulator with OS
//!   status 1.
//!
//! ## Discipline
//!
//! Each scenario runs in a SEPARATE bounded `dream escript` / OTP `escript`
//! subprocess. The crash app's top process is a bare `spawn_link`ed process
//! that `exit/1`s after a short delay (NOT a supervisor: `exit(Sup, normal)`
//! from an unlinked peer is a no-op for a trapping supervisor and would never
//! exercise the master's EXIT path). The script self-adds its ebin dir to the
//! code path. Differential, not golden: OTP is the oracle for the exit code.
//!
//! ## Skipped when OTP 29.0.1 is not installed.

use std::path::{Path, PathBuf};
use std::process::Command;

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn otp_bin(otp_root: &Path, name: &str) -> PathBuf {
    otp_root.join("bin").join(name)
}

fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm-cli"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm-cli missing: {bin:?}");
    bin
}

struct Run {
    stdout: String,
    stderr: String,
    code: i32,
}

fn run_otp_escript(otp_root: &Path, script: &Path) -> Run {
    let out = Command::new(otp_bin(otp_root, "escript"))
        .arg(script)
        .output()
        .expect("spawn OTP escript");
    Run {
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        code: out.status.code().unwrap_or(-1),
    }
}

fn run_dream_escript(otp_root: &Path, script: &Path) -> Run {
    let out = Command::new(dream_bin())
        .arg("escript")
        .arg(script)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn dream escript");
    Run {
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        code: out.status.code().unwrap_or(-1),
    }
}

fn tempdir() -> PathBuf {
    let mut p = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    p.push(format!(
        "dream-appcrash-test-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&p).expect("create tempdir");
    p
}

fn compile_erl(otp_root: &Path, dir: &Path, name: &str, src: &str) {
    let erl = dir.join(format!("{name}.erl"));
    std::fs::write(&erl, src).expect("write .erl source");
    let status = Command::new(otp_bin(otp_root, "erlc"))
        .arg("-o")
        .arg(dir)
        .arg(&erl)
        .status()
        .expect("spawn OTP erlc");
    assert!(status.success(), "OTP erlc failed for {name}");
}

/// Build the crash app fixture (callback module + `.app` resource) in `dir`.
/// `start/2` returns `{ok, Pid}` for a bare process that exits with `reason`
/// after a short delay. `normal` is the clean reason; any other atom is abnormal.
fn write_crash_fixture(otp_root: &Path, dir: &Path, reason: &str) {
    let exit_call = if reason == "normal" {
        "exit(normal)".to_string()
    } else {
        format!("exit({reason})")
    };
    let app_erl = format!(
        "-module(crash_app).\n\
         -behaviour(application).\n\
         -export([start/2, stop/1]).\n\
         start(_Type, _Args) ->\n\
         \x20   Pid = spawn_link(fun() -> timer:sleep(30), {exit_call} end),\n\
         \x20   {{ok, Pid}}.\n\
         stop(_) -> ok.\n"
    );
    compile_erl(otp_root, dir, "crash_app", &app_erl);
    let dot_app = "{application, crash,\n\
        \x20[{description, \"Crash\"},\n\
        \x20 {vsn, \"1.0.0\"},\n\
        \x20 {modules, [crash_app]},\n\
        \x20 {registered, []},\n\
        \x20 {applications, [kernel, stdlib]},\n\
        \x20 {mod, {crash_app, []}},\n\
        \x20 {env, []}]}.\n";
    std::fs::write(dir.join("crash.app"), dot_app).expect("write crash.app");
}

/// An escript that starts `crash` with `start_type`, then sleeps long enough for
/// the top process to exit and the AC to make its node-down decision, then
/// prints `SURVIVED`. If the node goes down first, the script never reaches the
/// print and the subprocess exits with the node-down code.
fn write_crash_script(dir: &Path, ebin: &Path, start_type: &str) -> PathBuf {
    let script = dir.join(format!("crash_{start_type}.escript"));
    let body = format!(
        "#!/usr/bin/env escript\n\
         main(_) ->\n\
         \x20   code:add_pathz(\"{ebin}\"),\n\
         \x20   R = application:start(crash, {start_type}),\n\
         \x20   io:format(\"start=~p~n\", [R]),\n\
         \x20   timer:sleep(400),\n\
         \x20   io:format(\"SURVIVED~n\"),\n\
         \x20   halt(0).\n",
        ebin = ebin.display(),
    );
    std::fs::write(&script, body).expect("write crash escript");
    script
}

/// Run one (start_type, reason) scenario through both VMs and return their Runs.
fn run_scenario(otp_root: &Path, start_type: &str, reason: &str) -> (Run, Run) {
    let dir = tempdir();
    write_crash_fixture(otp_root, &dir, reason);
    let script = write_crash_script(&dir, &dir, start_type);
    let otp = run_otp_escript(otp_root, &script);
    let dream = run_dream_escript(otp_root, &script);
    let _ = std::fs::remove_dir_all(&dir);
    (otp, dream)
}

/// The node-down scenarios: a `permanent` app whose top process crashes
/// (abnormal OR normal -- permanent goes down on either) and a `transient` app
/// whose top process crashes abnormally. Each must take the node down with the
/// SAME OS exit code on DREAM as on OTP (1, per the kernel-pid-terminated path).
#[test]
#[ignore = "daemon-spawn; flakes under parallel cargo load; run via `cargo test -- --ignored` or `just acceptance`"]
fn dream_application_crash_node_down_exit_code_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skip: dream_application_crash_node_down_exit_code_matches_otp requires mise OTP 29.0.1"
        );
        return;
    };

    let down_cases: &[(&str, &str)] = &[
        ("permanent", "boom"),
        ("permanent", "normal"),
        ("transient", "boom"),
    ];

    for (start_type, reason) in down_cases {
        let (otp, dream) = run_scenario(&otp_root, start_type, reason);

        // Oracle sanity: OTP takes the node down (no SURVIVED) with exit 1.
        assert!(
            !otp.stdout.contains("SURVIVED"),
            "[{start_type}/{reason}] OTP oracle: expected node-down (no SURVIVED), \
             got stdout={:?}",
            otp.stdout
        );
        assert_eq!(
            otp.code, 1,
            "[{start_type}/{reason}] OTP oracle: kernel-pid-terminated exit code is 1, got {}",
            otp.code
        );

        // DREAM must match: node goes down, same exit code.
        assert!(
            !dream.stdout.contains("SURVIVED"),
            "[{start_type}/{reason}] DREAM: node should be down (no SURVIVED), \
             got stdout={:?}",
            dream.stdout
        );
        assert_eq!(
            dream.code, otp.code,
            "[{start_type}/{reason}] node-down exit code diverged: dream={} otp={} \
             (an application-crash node-down must exit 1, matching OTP's \
             kernel-pid-terminated path -- not the generic boot-load-error code)",
            dream.code, otp.code
        );

        // DREAM must NOT leak a raw Rust debug dump of the reason term: OTP
        // prints a clean `Kernel pid terminated (...)` line, never a Rust
        // `[Int(123), Int(97), ...]` rendering of the ETF reason string.
        assert!(
            !dream.stderr.contains("Int(") && !dream.stdout.contains("Int("),
            "[{start_type}/{reason}] DREAM leaked a raw Rust debug dump of the \
             node-down reason term (OTP prints a clean kernel-terminated line):\n\
             stderr={:?}\nstdout={:?}",
            dream.stderr,
            dream.stdout
        );
    }
}

/// The complementary SURVIVE scenarios: `temporary` (any exit) and
/// `transient`-normal keep the node up, the script reaches `SURVIVED`, and both
/// VMs exit 0. Confirms the fix does not over-fire (turn a survivable exit into
/// a node-down).
#[test]
#[ignore = "daemon-spawn; flakes under parallel cargo load; run via `cargo test -- --ignored` or `just acceptance`"]
fn dream_application_crash_survivable_exit_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skip: dream_application_crash_survivable_exit_matches_otp requires mise OTP 29.0.1"
        );
        return;
    };

    let survive_cases: &[(&str, &str)] = &[
        ("temporary", "boom"),
        ("temporary", "normal"),
        ("transient", "normal"),
    ];

    for (start_type, reason) in survive_cases {
        let (otp, dream) = run_scenario(&otp_root, start_type, reason);

        assert!(
            otp.stdout.contains("SURVIVED"),
            "[{start_type}/{reason}] OTP oracle: expected node to survive, \
             got stdout={:?}",
            otp.stdout
        );
        assert_eq!(
            otp.code, 0,
            "[{start_type}/{reason}] OTP oracle: survivable exit code is 0, got {}",
            otp.code
        );
        assert!(
            dream.stdout.contains("SURVIVED"),
            "[{start_type}/{reason}] DREAM: node should survive, got stdout={:?}",
            dream.stdout
        );
        assert_eq!(
            dream.code, otp.code,
            "[{start_type}/{reason}] survivable exit code diverged: dream={} otp={}",
            dream.code, otp.code
        );
    }
}
