//! Real-OTP custody regressions for committed `dreamvm-test-support` fixtures.
//!
//! Each test compiles a small probe with the pinned `erlc`, stages the
//! committed fixture `.beam`, and drives it with the pinned `erl` under the
//! shared bounded process-group runner, so no VM a leg started outlives the
//! leg:
//!
//! * the heap-report fixture must keep its logger custody and select only
//!   the real maximum-heap report (`max_heap_size_flag`);
//! * a stalled coordinator must be answered by the exit-link driver's own
//!   `coord_timeout` over the oracle generator's standard-I/O `peer` call
//!   (`dist_exit_link_drv`);
//! * a failed remote-tracer acquisition must leave no probe tracer behind
//!   (`dist_spawn_seq_probe`).
//!
//! The pinned toolchain is resolved on disk; the tests skip when it is
//! absent.

#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use dreamvm_test::toolchain::{OtpInstallation, output_bounded};
use dreamvm_test_support::fixtures::fixture_bytes;

mod coord_timeout;
mod flag_report;
mod spawn_seq_tracer;

/// The wall-clock bound of one `erlc` or `erl` leg.
pub(crate) const WALL: Duration = Duration::from_secs(30);

/// Discovers the pinned OTP installation on disk without spawning any
/// child: from `DREAM_OTP_ROOT` when set, otherwise from the `erl` first on
/// `PATH`, whose installation root is the directory above its `bin`. A
/// present but wrong-pinned installation is a hard error; an absent
/// toolchain skips the leg.
pub(crate) fn require_pinned_otp() -> Option<OtpInstallation> {
    let root = match std::env::var_os("DREAM_OTP_ROOT") {
        Some(root) => PathBuf::from(root),
        None => erl_root_from_path()?,
    };
    let installation = OtpInstallation::from_root(&root).expect("resolve the discovered OTP root");
    installation
        .require_pinned_version()
        .expect("the discovered OTP installation is not the pinned release");
    Some(installation)
}

/// The installation root of the `erl` first on `PATH`, or `None` when `PATH`
/// carries no candidate that looks like an OTP installation.
fn erl_root_from_path() -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(format!("erl{}", std::env::consts::EXE_SUFFIX)))
        .find(|candidate| candidate.is_file())
        .and_then(|candidate| candidate.canonicalize().ok())
        .and_then(|erl| Some(erl.parent()?.parent()?.to_path_buf()))
        .filter(|root| root.join("releases").is_dir())
}

/// Stages the named committed fixtures into `dir`.
pub(crate) fn stage_fixtures(dir: &Path, fixtures: &[&str]) {
    for fixture in fixtures {
        std::fs::write(dir.join(format!("{fixture}.beam")), fixture_bytes(fixture))
            .expect("stage committed fixture");
    }
}

/// Compiles `source` as `module` into `dir` with the pinned `erlc`, bounded.
pub(crate) fn compile_probe(otp: &OtpInstallation, dir: &Path, module: &str, source: &str) {
    let path = dir.join(format!("{module}.erl"));
    std::fs::write(&path, source).expect("write probe source");
    let mut command = Command::new(otp.executable("erlc").expect("pinned erlc"));
    command
        .arg("-o")
        .arg(dir)
        .arg(&path)
        .env("ERL_CRASH_DUMP", "/dev/null");
    let output = output_bounded(&mut command, WALL);
    assert!(
        output.status.success(),
        "erlc failed for {module}:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Runs one probe entry under the pinned `erl`, bounded, and returns its
/// stdout. The first eval pins the engine flavor to stock OTP's `jit`, so a
/// DREAM compatibility symlink on the resolved path -- DREAM reports its own
/// `emu` flavor -- cannot masquerade as the canonical C BEAM.
pub(crate) fn run_probe(otp: &OtpInstallation, dir: &Path, module: &str, entry: &str) -> String {
    run_probe_with_args(otp, dir, module, entry, &[])
}

/// [`run_probe`] with extra emulator arguments ahead of the boot flags, for
/// probes that need a specific emulator setting (e.g. a process-table limit).
pub(crate) fn run_probe_with_args(
    otp: &OtpInstallation,
    dir: &Path,
    module: &str,
    entry: &str,
    extra_args: &[&str],
) -> String {
    let mut command = Command::new(otp.executable("erl").expect("pinned erl"));
    command
        .args(extra_args)
        .args(["-boot", "no_dot_erlang", "-noshell", "-pa"])
        .arg(dir)
        .arg("-eval")
        .arg("jit = erlang:system_info(emu_flavor).")
        .arg("-eval")
        .arg(format!(
            "io:format(\"~0p~n\", [{module}:{entry}()]), halt(0)."
        ))
        .env("ERL_CRASH_DUMP", "/dev/null");
    let output = output_bounded(&mut command, WALL);
    assert!(
        output.status.success(),
        "{module}:{entry} failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}
