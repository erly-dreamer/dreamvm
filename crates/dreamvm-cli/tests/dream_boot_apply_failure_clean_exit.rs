//! A fatal boot-apply failure must exit cleanly: a helpful message and a
//! non-zero exit code, with NO Tokio-shutdown panic and NO raw `Tuple([...])`
//! Debug dump of the boot-driver error term.
//!
//! Repro vehicle: `dreamvm elixir -e <expr>` with no Elixir install (none
//! embedded, none on PATH, `DREAM_ELIXIR_ROOT` unset). The launcher still
//! assembles the `-s elixir start_cli` boot directive; with the `elixir`
//! module absent, `dreamvm_boot_driver:handle_apply` raises `undef` and the
//! boot driver reports a fatal boot-apply failure. That is the generic
//! fatal-boot path, so the contract pinned here holds for ANY boot-apply
//! failure -- not just the Elixir-missing case.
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
/// must reach the `-s elixir start_cli` apply, which requires a real kernel
/// boot (hence real OTP `.beam` modules on the code path).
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
             (a real kernel boot is needed to reach the elixir:start_cli apply)"
        );
        return;
    };

    // No Elixir anywhere: clear DREAM_ELIXIR_ROOT and point PATH at a directory
    // with no `elixir`/`iex`/`mix`, so `discover_elixir_root` finds nothing and
    // the boot apply of `elixir:start_cli/0` hits `undef`.
    let mut cmd = Command::new(dream_bin());
    cmd.arg("elixir")
        .args(["-e", "IO.puts(:unreached)"])
        .env("DREAM_OTP_ROOT", &otp_root)
        .env_remove("DREAM_ELIXIR_ROOT")
        .env("PATH", "/nonexistent-no-elixir-here")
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

    // The existing helpful message is preserved: tell the user how to point
    // DREAM at an Elixir install.
    assert!(
        stderr.contains("no Elixir installation found"),
        "the Elixir-missing help message must still be printed:\n{stderr}"
    );
}
