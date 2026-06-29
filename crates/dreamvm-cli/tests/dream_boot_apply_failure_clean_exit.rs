//! A fatal boot-apply failure must exit cleanly: a helpful message and a
//! non-zero exit code, with NO Tokio-shutdown panic and NO raw `Tuple([...])`
//! Debug dump of the boot-driver error term.
//!
//! Repro vehicle: `dreamvm erl -noshell -s no_such_module_xyz start` -- a boot
//! `-s` directive applying a module that exists nowhere (not on disk, not in the
//! embedded OTP/Elixir blob), so `dreamvm_boot_driver:handle_apply` raises
//! `undef` and the boot driver reports a fatal boot-apply failure. That is the
//! generic fatal-boot path, so the contract pinned here holds for ANY boot-apply
//! failure. (The original vehicle was a disk-absent `elixir` module; it stopped
//! triggering once Elixir was EMBEDDED in the binary -- the blob serves `elixir`
//! regardless of `DREAM_ELIXIR_ROOT`/PATH, so the apply succeeded -- hence the
//! switch to a genuinely-missing module.)
//!
//! The two regressions this guards (both observed before the fix):
//!   1. A Tokio teardown panic -- `A Tokio 1.x context was found, but it is
//!      being shutdown` -- because the multi-thread runtime's Drop fired the
//!      still-armed `receive ... after T` wake timers
//!      (`schedule_receive_timer_wake`) after the time driver had shut down.
//!   2. The boot-driver error surfaced as a raw `Tuple([Atom(...)...])` Debug
//!      dump instead of OTP `~p` term notation.

use std::path::{Path, PathBuf};
use std::process::Command;

/// The `mise`-pinned OTP install root. `None` when not installed. The boot
/// must reach the `-s no_such_module_xyz start` apply, which requires a real
/// kernel boot (hence real OTP `.beam` modules on the code path).
fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

/// The DREAM binary under test.
fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm missing: {bin:?}");
    bin
}

#[test]
fn boot_apply_failure_exits_cleanly_without_tokio_panic_or_raw_tuple() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skip: boot_apply_failure_exits_cleanly_* requires mise OTP 29.0.1 \
             (a real kernel boot is needed to reach the no_such_module_xyz:start apply)"
        );
        return;
    };

    // A genuinely-absent boot module: `-s no_such_module_xyz start` applies a
    // module that exists nowhere (not on disk, not in the embedded OTP/Elixir
    // blob), so `dreamvm_boot_driver:handle_apply` hits `undef` and reports a
    // fatal boot-apply failure. The prior trigger -- a disk-absent `elixir`
    // module -- stopped working once Elixir was EMBEDDED in the binary (the blob
    // serves `elixir` regardless of DREAM_ELIXIR_ROOT/PATH, so the apply
    // succeeded and exited 0). The contract pinned here is generic to ANY fatal
    // boot-apply, so the trigger just has to be truly missing.
    let mut cmd = Command::new(dream_bin());
    cmd.arg("erl")
        .args([
            "-noshell",
            "-s",
            "no_such_module_xyz",
            "start",
            "-s",
            "init",
            "stop",
        ])
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off");

    let out = cmd.output().expect("spawn dreamvm elixir");
    let stderr = String::from_utf8_lossy(&out.stderr);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let code = out.status.code();

    // Non-zero exit (the boot-load failure code).
    assert_eq!(
        code,
        Some(3),
        "boot-apply failure must exit 3 (EXIT_LOAD_ERROR); got {code:?}\n\
         --- stderr ---\n{stderr}\n--- stdout ---\n{stdout}"
    );

    // No Tokio teardown panic on the way out.
    assert!(
        !stderr.contains("context was found"),
        "Tokio-shutdown panic leaked to stderr on the boot-apply-failure path:\n{stderr}"
    );
    assert!(
        !stderr.contains("PANIC"),
        "a panic leaked to stderr on the boot-apply-failure path:\n{stderr}"
    );

    // No raw Rust `Debug` dump of the boot-driver error term.
    assert!(
        !stderr.contains("Tuple(["),
        "raw Tuple([...]) Debug dump leaked to stderr instead of a clean message:\n{stderr}"
    );
    assert!(
        !stderr.contains("Atom { inner:"),
        "raw Atom Debug dump leaked to stderr instead of a clean message:\n{stderr}"
    );

    // (The former "no Elixir installation found" help-message assertion was
    // removed: Elixir is now embedded in the binary, so that disk-missing path is
    // unreachable in the default build. The contract pinned above -- a fatal
    // boot-apply exits 3 cleanly, with no Tokio-shutdown panic and no raw Debug
    // dump of the error term -- is the durable, trigger-agnostic part.)
}
