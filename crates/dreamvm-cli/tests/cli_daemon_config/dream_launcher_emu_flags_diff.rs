//! VERIFY differential: emulator launch flags accept-and-ignore vs pinned OTP.
//!
//! Stock `vm.args` files and release boot scripts routinely pass emulator flags
//! such as `+K true` (kernel poll), the `+M*` memory-allocator family, and the
//! `+B[c|d|i]` break-handling flags. DREAM is a single binary with no separate
//! `beam` to forward them to, so its launcher must **accept and ignore** these
//! flags rather than hard-erroring. This is the cheapest VERIFY and it protects
//! every launch script: a launcher that rejects `+K true` fails at boot before a
//! single line of the user's Erlang runs.
//!
//! The minimum bar is not "match OTP's behaviour of the flag" -- DREAM need not
//! implement kernel-poll or a slab allocator -- it is "do not crash". This
//! differential asserts, for each representative flag set, that DREAM boots to
//! the user's `-eval`, prints the marker, and exits 0, exactly as pinned OTP
//! `erl` does. OTP runs live as the oracle so an invalid flag string fails
//! loudly here rather than silently proving nothing.

#[allow(unused_imports)]
use crate::support;

use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// A `dreamvm` binary exposed under the `erl` launcher name (erlexec parses the
/// launcher basename; the `erl` persona is the one that takes emulator flags).
fn dream_erl(dir: &Path) -> PathBuf {
    let erl = dir.join("erl");
    symlink(support::dream_bin(), &erl).expect("create DREAM erl compatibility link");
    erl
}

/// Boot `launcher` with `flags` in front of a trivial `-eval` that prints a
/// marker and halts. Returns the process output. The marker proves the VM
/// reached user code; the exit status proves the launcher did not reject the
/// flags.
fn run_launcher(launcher: &Path, otp_root: &Path, flags: &[&str]) -> Output {
    let eval = "io:format(\"launcher_ok~n\"), halt(0).";
    Command::new(launcher)
        .args(flags)
        .args(["-noshell", "-eval", eval])
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off")
        .env("LANG", "C.UTF-8")
        .output()
        .expect("run launcher emulator-flag probe")
}

/// Representative emulator-flag sets a real `vm.args` / release launcher passes.
/// Each must boot cleanly on both OTP and DREAM.
const FLAG_SETS: &[&[&str]] = &[
    &["+K", "true"],
    &["+MBas", "aobf"],
    &["+MMscs", "1024"],
    &["+Bd"],
    &["+Bi"],
    &["+Bc"],
    &["+K", "true", "+MBas", "aobf", "+Bd"],
];

/// Neither the pinned OTP `erl` launcher nor DREAM's launcher hard-errors on the
/// accept-and-ignore emulator flags; both boot to the user's `-eval`, print the
/// marker, and exit 0. OTP is the live oracle (a bad flag string fails its
/// sanity assert loudly).
#[test]
#[ignore = "OTP-oracle subprocess; run via `cargo test -- --ignored` or `just acceptance`"]
fn dream_launcher_emu_flags_match_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: dream_launcher_emu_flags_match_otp requires mise OTP 29.0.5");
        return;
    };
    let scratch = support::tempdir("launcher-emu-flags");
    let erl = dream_erl(&scratch);
    let otp_erl = support::tool_bin(&otp_root, "erl");

    for flags in FLAG_SETS {
        let otp = run_launcher(&otp_erl, &otp_root, flags);
        let otp_out = String::from_utf8_lossy(&otp.stdout);
        assert!(
            otp.status.success() && otp_out.contains("launcher_ok"),
            "sanity: pinned OTP erl rejected {flags:?} (status {:?})\nstdout:\n{}\nstderr:\n{}",
            otp.status.code(),
            otp_out,
            String::from_utf8_lossy(&otp.stderr),
        );

        let dream = run_launcher(&erl, &otp_root, flags);
        let dream_out = String::from_utf8_lossy(&dream.stdout);
        assert!(
            dream.status.success() && dream_out.contains("launcher_ok"),
            "DREAM launcher hard-errored on accept-and-ignore emulator flags \
             {flags:?} (status {:?}); the minimum bar is accept-and-ignore, never \
             crash\nstdout:\n{}\nstderr:\n{}",
            dream.status.code(),
            dream_out,
            String::from_utf8_lossy(&dream.stderr),
        );
    }
}
