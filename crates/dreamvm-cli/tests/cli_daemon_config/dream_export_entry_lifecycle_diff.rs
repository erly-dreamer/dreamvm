//! Export entries that `binary_to_term(Bin, [safe])` accepts match pinned OTP's.
//!
//! A safe decode admits an `EXPORT_EXT` only when its `M:F/A` has an active
//! export entry (`erts_active_export_entry` in `dec_term`). OTP makes an entry
//! for every bif.tab BIF at boot, for every export of loaded code, and for each
//! import and `fun M:F/A` literal a loaded module carries. A trusted decode
//! makes a stub that becomes active with the next code change. No entry is ever
//! removed, so deleting, purging, or reloading a module without an export keeps
//! the entry. The same committed escript runs under pinned OTP and DREAM.

#[allow(unused_imports)]
use crate::support;

use std::process::Command;
use std::time::Duration;

use support::{
    assert_result_lines_match, dream_bin, otp_root, result_lines, run_bounded, run_otp_escript,
    tempfile,
};

const PROBE: &str = include_str!("../fixtures/export_entry_lifecycle.escript");

/// The probe compiles five small modules; everything else is VM startup.
const DREAM_BUDGET: Duration = Duration::from_secs(90);

#[test]
fn safe_decode_export_entries_match_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = tempfile("export-entry-lifecycle", ".escript", PROBE);

    let otp = run_otp_escript(&otp_root, script.as_ref(), &[]);
    let otp_lines = result_lines(&otp);
    assert_eq!(otp_lines.len(), 48, "OTP probe did not complete:\n{otp}");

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
        "safe-decode export entries",
    );
}
