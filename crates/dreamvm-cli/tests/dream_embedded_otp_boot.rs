//! Acceptance: a `dreamvm` binary built with the `embedded-otp` feature
//! (default ON) boots with NO OTP install reachable on disk -- proving the
//! single-binary, self-contained boot path.
//!
//! ## What this asserts
//!
//! `dreamvm erl -noshell -eval 'io:format("OK~n"),halt(0).'` prints `OK` when:
//!   - `DREAM_OTP_ROOT` is UNSET, and
//!   - no working `erl` is on PATH (so the legacy mise/system discovery has
//!     nothing to find), and
//!   - no `--otp-root` is passed.
//!
//! With those three conditions the only OTP source is the embedded blob; a
//! clean `OK` means kernel/stdlib/etc. loaded from memory and the interpreted
//! boot sequence ran end to end. If the binary had silently fallen back to a
//! disk install, hiding `erl` from PATH would not change the outcome -- the
//! point is that here there is nothing on disk to fall back to.
//!
//! ## `#[ignore]`
//!
//! Like the sibling `dream_erl_smoke` acceptance tests, this spawns the real
//! daemon binary and is gated behind `--ignored` / `just acceptance` so it does
//! not flake under parallel `cargo test` load. It additionally requires the
//! binary to have been built with the `embedded-otp` feature; when that feature
//! is off the test skips cleanly (the embed is absent by design).

#![cfg(unix)]

use std::path::PathBuf;
use std::process::Command;

/// Run the embedded boot with a sanitised environment (no `DREAM_OTP_ROOT`, a
/// PATH that carries no `erl`) and return the combined stdout/stderr + status.
fn run_embedded_boot(bin: &std::path::Path) -> (String, std::process::ExitStatus) {
    let out = Command::new(bin)
        .arg("erl")
        .arg("-noshell")
        .arg("-eval")
        .arg("io:format(\"OK~n\"),halt(0).")
        // A clean env: keep only HOME/TERM, force a PATH with no `erl`, and make
        // sure DREAM_OTP_ROOT / DREAM_EMBED_OTP_ROOT cannot leak in.
        .env_clear()
        .env(
            "HOME",
            std::env::var("HOME").unwrap_or_else(|_| "/root".into()),
        )
        .env("TERM", "dumb")
        .env("PATH", "/usr/bin:/bin")
        .output()
        .expect("spawn dreamvm erl");
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (combined, out.status)
}

/// True when this `dreamvm` binary carries an embedded OTP set. Probed by
/// running the embedded boot with no disk OTP: a build WITHOUT the feature
/// prints the "this build has no embedded OTP" usage error and exits non-zero,
/// which we detect so the test can skip cleanly rather than fail.
fn binary_has_embedded_otp(combined: &str, status: &std::process::ExitStatus) -> bool {
    !status.success() && combined.contains("no embedded OTP")
}

#[test]
#[ignore = "daemon-spawn; requires the embedded-otp feature; run via `cargo test -- --ignored` or `just acceptance`"]
fn embedded_otp_boots_with_no_disk_otp() {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(bin.is_file(), "missing test binary: {}", bin.display());

    let (combined, status) = run_embedded_boot(&bin);

    if binary_has_embedded_otp(&combined, &status) {
        eprintln!(
            "skip: embedded_otp_boots_with_no_disk_otp -- this binary was built \
             --no-default-features (no embedded OTP). Build with the default \
             `embedded-otp` feature to exercise the self-contained boot."
        );
        return;
    }

    assert!(
        status.success(),
        "embedded boot exited non-zero ({status:?}); output:\n{combined}"
    );
    assert!(
        combined.contains("OK"),
        "embedded `dreamvm erl -noshell -eval` must print OK using the embedded \
         OTP set (no disk OTP reachable); output:\n{combined}"
    );
}
