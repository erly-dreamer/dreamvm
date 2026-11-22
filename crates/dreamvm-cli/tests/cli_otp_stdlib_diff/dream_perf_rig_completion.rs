//! Completion and mode-contract checks for the committed fixed-work message
//! rigs.
//!
//! The elapsed values are deliberately not compared between runtimes. This
//! test protects the stable output schema and proves that both DREAM and the
//! pinned OTP complete exactly the requested work at a small fixture size.
//! Each rig asserts `system_info(schedulers) =:= 1`, so a successful record
//! also proves its escript emulator directive selected the intended runtime
//! scheduler count.

#[allow(unused_imports)]
use crate::support;

use std::path::{Path, PathBuf};

use support::{otp_root, run_dream_escript, run_otp_escript};

fn rig_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../scripts/perf-rigs")
        .join(name)
}

fn assert_completion_record(output: &str, engine: &str, workload: &str, requested: u64) {
    let prefix = "schema=dreamvm-perf-v1 ";
    let records: Vec<_> = output
        .lines()
        .filter(|line| line.starts_with(prefix))
        .collect();
    assert_eq!(
        records.len(),
        1,
        "{engine} {workload} must emit one completion record:\n{output}"
    );

    let fields: Vec<_> = records[0].split_ascii_whitespace().collect();
    assert_eq!(
        fields.len(),
        5,
        "{engine} {workload} completion schema changed: {}",
        records[0]
    );
    assert_eq!(fields[0], "schema=dreamvm-perf-v1");
    assert_eq!(fields[1], format!("workload={workload}"));

    let reported_requested = fields[2]
        .strip_prefix("requested=")
        .and_then(|value| value.parse::<u64>().ok());
    let completed = fields[3]
        .strip_prefix("completed=")
        .and_then(|value| value.parse::<u64>().ok());
    let elapsed_ms = fields[4]
        .strip_prefix("elapsed_ms=")
        .and_then(|value| value.parse::<u64>().ok());

    assert_eq!(
        reported_requested,
        Some(requested),
        "record: {}",
        records[0]
    );
    assert_eq!(completed, Some(requested), "record: {}", records[0]);
    assert!(elapsed_ms.is_some(), "record: {}", records[0]);
}

#[test]
fn raw_pingpong_rig_reports_exact_completion() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    const REQUESTED: &str = "7";
    let script = rig_path("pingpong.escript");

    let otp = run_otp_escript(&otp_root, &script, &[REQUESTED]);
    assert_completion_record(&otp, "OTP", "pingpong", 7);

    let dream = run_dream_escript(&otp_root, &script, &[REQUESTED]);
    assert_completion_record(&dream, "DREAM", "pingpong", 7);
}

#[test]
fn gen_server_protocol_ladder_selects_each_mode_and_completes_exact_work() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = rig_path("gs_pingpong.escript");

    for (mode, workload) in [
        ("call_infinity", "gs_pingpong_call_infinity"),
        ("send_request", "gs_pingpong_send_request"),
        ("call_default", "gs_pingpong_call_default"),
    ] {
        for (requested_arg, requested) in [("0", 0), ("7", 7)] {
            let args = [mode, requested_arg];
            let otp = run_otp_escript(&otp_root, &script, &args);
            assert_completion_record(&otp, "OTP", workload, requested);

            let dream = run_dream_escript(&otp_root, &script, &args);
            assert_completion_record(&dream, "DREAM", workload, requested);
        }
    }
}
