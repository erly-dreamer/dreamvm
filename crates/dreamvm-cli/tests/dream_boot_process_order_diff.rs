//! Differential coverage for the processes the emulator starts at boot.
//!
//! `erl_start` (`erl_init.c`) starts `init` first (`erl_first_process_otp`),
//! then the system processes in order: `erts_code_purger` and
//! `erts_literal_area_collector` at high priority, the dirty-process signal
//! handlers, and `erts_trace_cleaner` at normal priority. `init` holds the
//! lowest pid, and the system processes follow it in that order.
//!
//! DREAM's pid names the scheduler a process runs on, so its pid text differs
//! from OTP's and only the order of the pids is compared. With two or three
//! schedulers the round-robin placement interleaves pid numbers, so the probe
//! runs with one and with four. DREAM starts no dirty-process signal
//! handlers, and `parent` is `undefined` for every process; both are recorded
//! in the OTP parity gaps and left out of the comparison.

mod support;

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use dreamvm_test_toolchain::output_bounded;
use support::{dream_bin, otp_root, tool_bin};

const PROBE: &str = "\
    Init = whereis(init),\
    Boot = [{erts_code_purger,start,0}, {erts_literal_area_collector,start,0},\
            {erts_trace_cleaner,start,0}],\
    Info = fun(P, Item) -> element(2, hd(process_info(P, [Item]))) end,\
    Sys = [P || P <- processes(), lists:member(Info(P, initial_call), Boot)],\
    io:format(\"order=~w~n\", [[{Info(P, initial_call), Info(P, priority)}\
                              || P <- lists:sort([Init | Sys])]]),\
    io:format(\"init_lowest=~w~n\", [Init =:= hd(lists:sort(processes()))]),\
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
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off"));
    (otp, dream)
}

#[test]
fn boot_processes_start_in_erl_start_order_like_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    for schedulers in ["1", "4"] {
        let (otp, dream) = run_both(&otp_root, schedulers);
        assert_eq!(
            otp.lines().collect::<Vec<_>>(),
            [
                "order=[{{erl_init,start,2},normal},{{erts_code_purger,start,0},high},\
                 {{erts_literal_area_collector,start,0},high},\
                 {{erts_trace_cleaner,start,0},normal}]",
                "init_lowest=true",
            ],
            "pinned OTP boot order changed (+S {schedulers})"
        );
        assert_eq!(
            dream, otp,
            "DREAM boot order diverged from OTP (+S {schedulers})"
        );
    }
}
