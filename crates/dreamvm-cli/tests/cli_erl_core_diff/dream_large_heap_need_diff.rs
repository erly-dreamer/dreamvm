//! A heap need beyond 16 bits runs exactly as on pinned OTP.
//!
//! OTP's loader accepts any `test_heap` need up to `i32::MAX` words. The probe
//! assembles one that reserves 66001 words before building a 66000-element tuple,
//! loads it with `code:load_binary/3`, and builds the tuple from three kinds of
//! element. The same committed escript runs under pinned OTP and DREAM.

#[allow(unused_imports)]
use crate::support;

use std::process::Command;
use std::time::Duration;

use support::{
    assert_result_lines_match, dream_bin, otp_root, result_lines, run_bounded, run_otp_escript,
    tempfile,
};

const PROBE: &str = include_str!("../fixtures/large_heap_need.escript");

/// Assembling and loading the module takes well under a second; the rest is VM startup.
const DREAM_BUDGET: Duration = Duration::from_secs(90);

#[test]
fn heap_need_beyond_sixteen_bits_matches_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = tempfile("large-heap-need", ".escript", PROBE);

    let otp = run_otp_escript(&otp_root, script.as_ref(), &[]);
    let otp_lines = result_lines(&otp);
    assert_eq!(otp_lines.len(), 3, "OTP probe did not complete:\n{otp}");

    let mut cmd = Command::new(dream_bin());
    cmd.arg("escript")
        .arg(&script)
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off");
    let run = run_bounded(cmd, DREAM_BUDGET);
    let dream = format!("{}{}", run.stdout, run.stderr);
    assert!(
        !run.timed_out,
        "DREAM exceeded {DREAM_BUDGET:?}; partial output:\n{dream}"
    );
    assert_result_lines_match(
        &result_lines(&dream),
        &otp_lines,
        &run.stderr,
        "large heap need",
    );
}
