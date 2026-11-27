//! Differential: the per-VM settings emulator flags select at boot, DREAM vs
//! the pinned OTP 29.0.5.
//!
//! `erl_init.c` fixes these once at boot: `+pc` the printable range
//! `io:printable_range/0` reports (latin1 by default), `+fnl`/`+fnu`/`+fna`
//! the filename encoding `file:native_name_encoding/0` reports, with its
//! `w|i|e` suffix, and `+W` the `error_logger:warning_map/0` mode.

#[allow(unused_imports)]
use crate::support;

use std::process::Command;
use std::time::Duration;

const PROBE: &str = "io:format(\"settings=~0p~n\", [{io:printable_range(), \
    file:native_name_encoding(), error_logger:warning_map()}]), halt().";

fn settings(mut command: Command) -> String {
    let run = support::run_bounded(
        {
            command.args(["-noshell", "-eval", PROBE]);
            command
        },
        Duration::from_secs(60),
    );
    assert!(
        !run.timed_out && run.status.success(),
        "probe failed: {:?}\n{}\n{}",
        run.status,
        run.stdout,
        run.stderr
    );
    run.stdout
        .lines()
        .find_map(|line| line.strip_prefix("settings="))
        .unwrap_or_else(|| panic!("no settings line in:\n{}", run.stdout))
        .to_owned()
}

#[test]
fn emulator_flags_select_the_same_vm_settings_as_otp() {
    let Some(otp_root) = support::otp_root() else {
        return;
    };
    for flags in [
        &[][..],
        &["+pc", "unicode"],
        &["+pc", "latin1"],
        &["+fnl"],
        &["+fnue"],
        &["+W", "i"],
        &["+W", "e"],
    ] {
        let mut otp = Command::new(support::tool_bin(&otp_root, "erl"));
        otp.args(flags);
        let mut dream = Command::new(support::dream_bin());
        dream
            .arg("erl")
            .args(flags)
            .env("DREAMVM_OTP_ROOT", &otp_root)
            .env("DREAMVM_LOG", "off")
            .env("RUST_LOG", "off");
        assert_eq!(
            settings(dream),
            settings(otp),
            "emulator flags {flags:?} select different settings"
        );
    }
}
