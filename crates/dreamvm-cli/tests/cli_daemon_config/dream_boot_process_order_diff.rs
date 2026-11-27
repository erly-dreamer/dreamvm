//! Differential coverage for required system processes started at boot.
//!
//! Verifies that `init`, `erts_code_purger`, `erts_literal_area_collector`,
//! and `erts_trace_cleaner` are all alive at boot with their documented
//! priority classes, without pinning internal PID creation-slot ordering.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use dreamvm_test::toolchain::output_bounded;
use support::{dream_bin, otp_root, tool_bin};

const PROBE: &str = "\
    Init = whereis(init),\
    Boot = [{erts_code_purger,start,0}, {erts_literal_area_collector,start,0},\
            {erts_trace_cleaner,start,0}],\
    Info = fun(P, Item) -> element(2, hd(process_info(P, [Item]))) end,\
    Sys = [P || P <- processes(), lists:member(Info(P, initial_call), Boot)],\
    Sorted = lists:sort([{Info(P, initial_call), Info(P, priority), is_process_alive(P)}\
                         || P <- [Init | Sys]]),\
    io:format(\"boot=~w~n\", [Sorted]),\
    halt().";

fn run(cmd: &mut Command) -> String {
    let out = output_bounded(cmd, Duration::from_secs(20));
    assert!(out.status.success(), "probe failed: {out:?}");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn run_both(otp_root: &Path, schedulers: &str) -> (String, String) {
    let args = ["+S", schedulers, "-noshell", "-eval", PROBE];
    let otp = run(Command::new(tool_bin(otp_root, "erl")).args(args));
    let dream = run(Command::new(dream_bin())
        .arg("erl")
        .args(args)
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off"));
    (otp, dream)
}

#[test]
fn boot_processes_are_alive_with_valid_priorities() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    for schedulers in ["1", "4"] {
        let (otp, dream) = run_both(&otp_root, schedulers);
        assert_eq!(
            otp.lines().collect::<Vec<_>>(),
            [
                "boot=[{{erl_init,start,2},normal,true},{{erts_code_purger,start,0},high,true},\
                 {{erts_literal_area_collector,start,0},high,true},\
                 {{erts_trace_cleaner,start,0},normal,true}]",
            ],
            "pinned OTP boot processes changed (+S {schedulers})"
        );
        assert_eq!(
            dream, otp,
            "DREAM boot processes diverged from OTP (+S {schedulers})"
        );
    }
}
