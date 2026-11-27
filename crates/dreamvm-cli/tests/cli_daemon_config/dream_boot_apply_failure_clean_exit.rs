//! A fatal boot-apply failure exits with the pinned OTP's status, with NO
//! Tokio-shutdown panic and NO raw `Tuple([...])` Debug dump of the boot-driver
//! error term.
//!
//! OTP's `init` reports such a failure through `crash/2`, that is
//! `halt("Runtime terminating during boot (...)")` (`init.erl`), which writes a
//! crash dump and exits 1. DREAM's CLI runs `-s` through its own boot driver and
//! prints a different message; the exit status is the part compared here.
//!
//! Repro vehicle: `dreamvm erl -noshell -s no_such_module_xyz start` -- a boot
//! `-s` directive applying a module that exists nowhere (not on disk, not in the
//! embedded OTP/Elixir blob), so `dreamvm_boot_driver:handle_apply` raises
//! `undef` and the boot driver reports a fatal boot-apply failure. That is the
//! generic fatal-boot path, so the contract pinned here holds for ANY boot-apply
//! failure. (The original vehicle was a disk-absent `elixir` module; it stopped
//! triggering once Elixir was EMBEDDED in the binary -- the blob serves `elixir`
//! regardless of `DREAMVM_ELIXIR_ROOT`/PATH, so the apply succeeded -- hence the
//! switch to a genuinely-missing module.)
//!
//! The two regressions this guards (both observed before the fix):
//!   1. A Tokio teardown panic -- `A Tokio 1.x context was found, but it is
//!      being shutdown` -- because the multi-thread runtime's Drop fired the
//!      still-armed `receive ... after T` wake timers
//!      (`schedule_receive_timer_wake`) after the time driver had shut down.
//!   2. The boot-driver error surfaced as a raw `Tuple([Atom(...)...])` Debug
//!      dump instead of OTP `~p` term notation.

use std::process::Command;

#[allow(unused_imports)]
use crate::support;

#[test]
fn boot_apply_failure_exits_cleanly_without_tokio_panic_or_raw_tuple() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!(
            "skip: boot_apply_failure_exits_cleanly_* requires mise OTP 29.0.5 \
             (a real kernel boot is needed to reach the no_such_module_xyz:start apply)"
        );
        return;
    };

    // A genuinely-absent boot module: `-s no_such_module_xyz start` applies a
    // module that exists nowhere (not on disk, not in the embedded OTP/Elixir
    // blob), so `dreamvm_boot_driver:handle_apply` hits `undef` and reports a
    // fatal boot-apply failure. The prior trigger -- a disk-absent `elixir`
    // module -- stopped working once Elixir was EMBEDDED in the binary (the blob
    // serves `elixir` regardless of DREAMVM_ELIXIR_ROOT/PATH, so the apply
    // succeeded and exited 0). The contract pinned here is generic to ANY fatal
    // boot-apply, so the trigger just has to be truly missing.
    let args = [
        "-noshell",
        "-s",
        "no_such_module_xyz",
        "start",
        "-s",
        "init",
        "stop",
    ];
    let scratch = support::tempdir("boot-apply-failure");
    let oracle = Command::new(otp_root.join("bin/erl"))
        .args(args)
        .current_dir(&*scratch)
        .env("ERL_CRASH_DUMP_SECONDS", "0")
        .output()
        .expect("spawn pinned OTP erl");

    let mut cmd = Command::new(support::dream_bin());
    cmd.arg("erl")
        .args(args)
        .current_dir(&*scratch)
        .env("ERL_CRASH_DUMP_SECONDS", "0")
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off");

    let out = cmd.output().expect("spawn dreamvm erl");
    let stderr = String::from_utf8_lossy(&out.stderr);
    let stdout = String::from_utf8_lossy(&out.stdout);

    assert_eq!(oracle.status.code(), Some(1), "OTP oracle: {oracle:?}");
    assert_eq!(
        out.status.code(),
        oracle.status.code(),
        "boot-apply failure must exit with OTP's status\n\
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
}
