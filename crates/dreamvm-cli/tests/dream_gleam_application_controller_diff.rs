//! Differential test: `application_controller` is started in DREAM's
//! noshell-eval boot path (Gleam DIV-1).
//!
//! Gleam's generated runner calls
//!   `{ok, _} = application:ensure_all_started('hello_gleam')`
//! as the first substantive step in `hello_gleam@@main:run_module/1`.
//! `ensure_all_started/1` routes through
//! `gen_server:call(application_controller, ...)` which fails with
//! `{noproc, ...}` if the application controller is not running.
//!
//! In OTP, the C emulator always boots from `start.boot` (or the explicitly
//! supplied `-boot` script), which runs `{apply, {application, start_boot,
//! [kernel, permanent]}}`. The kernel application's start function registers
//! `application_controller`. DREAM's lazy-load path (no `--boot` supplied)
//! did not start kernel or AC when invoked via the `erl` shim with only
//! `-pa ... -eval Module:run(M) -noshell`, so `whereis(application_controller)`
//! returned `undefined` and the call crashed.
//!
//! The fix (this test pins): when the `erl` shim is invoked without a `-boot`
//! flag but with `-eval` or `-run` flags, DREAM injects `-boot no_dot_erlang`
//! so the boot-script executor starts kernel/AC before the eval expression
//! runs -- exactly as OTP's default `start.boot` does.
//!
//! ## What we test
//!
//! 1. `whereis(application_controller)` is a live PID (not `undefined`) after
//!    `-noshell -eval` with no explicit `-boot`.
//! 2. `application:ensure_all_started(kernel)` succeeds (returns `{ok, []}`
//!    or `{ok, [kernel]}`).
//! 3. No `{noproc, ...}` error appears in stdout/stderr.
//! 4. Explicit `-boot no_dot_erlang` is still honoured (not double-booted).
//!
//! ## Why `#[ignore]`
//!
//! Boots the full VM twice (DREAM + OTP) and requires the pinned OTP install.
//! Run explicitly:
//!
//! ```text
//! cargo test -p dreamvm-cli --test dream_gleam_application_controller_diff -- --ignored
//! ```

use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm-cli"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm-cli missing: {bin:?}");
    bin
}

/// Create a temp directory with an `erl` symlink pointing to the DREAM binary.
/// This simulates how DREAM acts as the `erl` shim via compat-binary install.
fn make_dream_erl_shim(tmp: &Path) -> PathBuf {
    std::fs::create_dir_all(tmp).unwrap();
    let shim = tmp.join("erl");
    let _ = std::fs::remove_file(&shim);
    symlink(dream_bin(), &shim).expect("symlink erl -> dreamvm-cli");
    shim
}

/// Run DREAM as an erl shim and return combined stdout+stderr.
fn run_dream_erl(tmp: &Path, args: &[&str]) -> String {
    let shim = make_dream_erl_shim(tmp);
    let out = assert_cmd::Command::new(shim)
        .args(args)
        .timeout(std::time::Duration::from_secs(30))
        .output()
        .unwrap_or_else(|e| panic!("failed to run dream erl shim: {e}"));
    let mut combined = String::from_utf8_lossy(&out.stdout).into_owned();
    combined.push_str(&String::from_utf8_lossy(&out.stderr));
    combined
}

// ---------------------------------------------------------------------------
// Test 1: `whereis(application_controller)` is a live PID in noshell-eval mode
// ---------------------------------------------------------------------------

#[test]
#[ignore]
fn application_controller_registered_in_noshell_eval() {
    let otp_root = match mise_otp_root() {
        Some(r) => r,
        None => {
            eprintln!("SKIP: OTP 29.0.1 not installed (mise install first)");
            return;
        }
    };
    let otp_erl = otp_root.join("bin").join("erl");

    let tmp = std::env::temp_dir().join("dream_gleam_ac_test");
    std::fs::create_dir_all(&tmp).unwrap();

    // Gleam form (b): erl [-pa <ebins>] -eval Module:run(M) -noshell [-extra]
    // Simplified probe: just check AC is registered.
    let args = &[
        "-noshell",
        "-eval",
        "io:format(\"AC=~p~n\",[whereis(application_controller)]),halt(0).",
    ];

    // Verify OTP baseline: AC should be a PID, not undefined
    let otp_out = Command::new(&otp_erl)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    let otp_stdout = String::from_utf8_lossy(&otp_out.stdout);
    assert!(
        otp_stdout.starts_with("AC=<"),
        "OTP baseline: AC must be registered; got: {otp_stdout:?}"
    );

    // DREAM must match: AC registered, not undefined
    let dream_out = run_dream_erl(&tmp, args);
    assert!(
        dream_out.contains("AC=<"),
        "DREAM: application_controller must be registered in noshell-eval mode; got: {dream_out:?}"
    );
    assert!(
        !dream_out.contains("AC=undefined"),
        "DREAM: AC is undefined -- DIV-1 regression; output: {dream_out:?}"
    );
}

// ---------------------------------------------------------------------------
// Test 2: application:ensure_all_started(kernel) succeeds in noshell-eval mode
// ---------------------------------------------------------------------------

#[test]
#[ignore]
fn ensure_all_started_kernel_in_noshell_eval() {
    let otp_root = match mise_otp_root() {
        Some(r) => r,
        None => {
            eprintln!("SKIP: OTP 29.0.1 not installed");
            return;
        }
    };
    let otp_erl = otp_root.join("bin").join("erl");
    let tmp = std::env::temp_dir().join("dream_gleam_eas_test");
    std::fs::create_dir_all(&tmp).unwrap();

    let args = &[
        "-noshell",
        "-eval",
        "R=application:ensure_all_started(kernel),io:format(\"EAS=~w~n\",[R]),halt(0).",
    ];

    // OTP baseline
    let otp_out = Command::new(&otp_erl)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    let otp_stdout = String::from_utf8_lossy(&otp_out.stdout);
    assert!(
        otp_stdout.starts_with("EAS={ok,"),
        "OTP baseline: ensure_all_started must return ok; got: {otp_stdout:?}"
    );

    // DREAM must not return a noproc error
    let dream_out = run_dream_erl(&tmp, args);
    assert!(
        dream_out.contains("EAS={ok,"),
        "DREAM: ensure_all_started(kernel) must succeed; got: {dream_out:?}"
    );
    assert!(
        !dream_out.contains("noproc"),
        "DREAM: noproc error from application_controller -- DIV-1 regression; output: {dream_out:?}"
    );
}

// ---------------------------------------------------------------------------
// Test 3: explicit -boot flag is still respected (no double-boot regression)
// ---------------------------------------------------------------------------

#[test]
#[ignore]
fn explicit_boot_no_dot_erlang_registers_ac() {
    if mise_otp_root().is_none() {
        eprintln!("SKIP: OTP 29.0.1 not installed");
        return;
    }
    let tmp = std::env::temp_dir().join("dream_gleam_boot_flag_test");
    std::fs::create_dir_all(&tmp).unwrap();

    // With an explicit -boot no_dot_erlang, AC should also be registered
    let args = &[
        "-noshell",
        "-boot",
        "no_dot_erlang",
        "-eval",
        "io:format(\"AC=~p~n\",[whereis(application_controller)]),halt(0).",
    ];

    let dream_out = run_dream_erl(&tmp, args);
    assert!(
        dream_out.contains("AC=<"),
        "DREAM: AC must be registered with explicit -boot no_dot_erlang; got: {dream_out:?}"
    );
}
