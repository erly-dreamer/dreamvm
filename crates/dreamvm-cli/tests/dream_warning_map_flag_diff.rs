//! Differential test for the `+W <w|i|e>` emulator flag -> `error_logger:warning_map/0`.
//!
//! OTP 29's `+W` flag sets the mapping of warning-level events for the legacy
//! `error_logger` surface. It is read back by the `error_logger:warning_map/0`
//! BIF (`erts/emulator/beam/erl_bif_info.c::error_logger_warning_map_0`, backed
//! by the `erts_error_logger_warnings` global set in
//! `erts/emulator/beam/erl_init.c::erl_start` `case 'W'`):
//!
//! - `+W w` (and the default, no flag) -> `warning`
//! - `+W i`                            -> `info`
//! - `+W e`                            -> `error`
//!
//! Verified on OTP 29.0.1 (this box):
//!   `erl +W e -noshell -eval 'io:format("~p~n",[error_logger:warning_map()])'`
//!   -> `error`.
//!
//! This is a single-node-observable BIF surface (not a "port/driver warning
//! knob"): a user can call `error_logger:warning_map/0` directly, and
//! `error_logger:maybe_map_warnings/3` consults it to remap warning reports to
//! `error`/`info`. DREAM hardcoded `warning` in every configuration, so
//! `dreamvm erl +W e` diverged from C BEAM. This test captures DREAM's
//! `error_logger:warning_map/0` under each `+W` mode and asserts it matches
//! OTP-29 on the same invocation.

use std::path::{Path, PathBuf};
use std::process::Command;

/// The `mise`-pinned OTP install root. `None` when not installed (CI without
/// `mise install` skips rather than fails).
fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn otp_erl(otp_root: &Path) -> PathBuf {
    otp_root.join("bin").join("erl")
}

/// The DREAM binary under test, invoked as the `erl` subcommand.
fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm missing: {bin:?}");
    bin
}

const WARN_PROBE: &str = "io:format(\"~p~n\", [error_logger:warning_map()]), halt(0).";

/// Trimmed stdout of OTP `erl [+W <mode>] -noshell -eval <WARN_PROBE>`.
fn run_otp(otp_root: &Path, w_mode: Option<&str>) -> String {
    let mut cmd = Command::new(otp_erl(otp_root));
    if let Some(m) = w_mode {
        cmd.arg("+W").arg(m);
    }
    let out = cmd
        .arg("-noshell")
        .arg("-eval")
        .arg(WARN_PROBE)
        .output()
        .expect("spawn OTP erl");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Trimmed stdout of `dreamvm erl [+W <mode>] -noshell -eval <WARN_PROBE>`.
fn run_dream(otp_root: &Path, w_mode: Option<&str>) -> String {
    let mut cmd = Command::new(dream_bin());
    cmd.arg("erl");
    if let Some(m) = w_mode {
        cmd.arg("+W").arg(m);
    }
    let out = cmd
        .arg("-noshell")
        .arg("-eval")
        .arg(WARN_PROBE)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn dreamvm erl");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// For each `+W` mode (and the default), DREAM's `error_logger:warning_map/0`
/// must equal OTP-29's on the same invocation.
#[test]
fn warning_map_flag_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: warning_map_flag_matches_otp requires mise OTP 29.0.1");
        return;
    };

    // (flag, expected OTP atom) -- the expectation is asserted against OTP live
    // as a sanity gate, then DREAM is compared to OTP.
    let cases = [
        (None, "warning"),
        (Some("w"), "warning"),
        (Some("i"), "info"),
        (Some("e"), "error"),
    ];

    for (w_mode, expected) in cases {
        let otp = run_otp(&otp_root, w_mode);
        assert_eq!(
            otp, expected,
            "sanity: OTP error_logger:warning_map() under +W {w_mode:?} must be {expected:?}"
        );

        let dream = run_dream(&otp_root, w_mode);
        assert_eq!(
            dream, otp,
            "DREAM error_logger:warning_map() diverged under +W {w_mode:?}: \
             dream={dream:?} otp={otp:?} (the +W flag sets the warning-map BIF result; \
             DREAM hardcoded `warning`)"
        );
    }
}
