//! Large maps with compound keys scale like OTP's.
//!
//! OTP stores a map of more than 32 keys as a hash trie, so putting, updating,
//! reading, or removing one key costs `O(log N)` whatever the key is. DREAM
//! once did that only for immediate keys: a tuple key made `M#{K => V}`
//! rebuild the whole map and a lookup scan every pair, and `maps:remove/2`,
//! `maps:from_list/1`, and `maps:merge/2` rebuilt or scanned the map too. Loops
//! that grow a map one key at a time, as the compiler's own passes do, then ran
//! in quadratic time: an escript took minutes to compile on DREAM.
//!
//! The probe drives each operation over 8000 tuple keys. On OTP and on DREAM
//! that takes well under a second; the quadratic paths took minutes. The
//! results must match OTP's and DREAM must finish within a bound far above the
//! linear cost and far below the quadratic one. Each result is summarised
//! independently of the map's iteration order.
//!
//! Both engines execute the same committed BEAM probe compiled by pinned OTP.

#[allow(unused_imports)]
use crate::support;

use std::process::Command;
use std::time::Duration;

use support::{
    assert_result_lines_match, dream_bin, otp_root, result_lines, run_bounded, run_otp_escript,
    tempdir,
};

/// Linear work finishes in seconds even on an unoptimised build under load;
/// the quadratic paths needed minutes.
const DREAM_BUDGET: Duration = Duration::from_secs(60);

#[test]
fn dream_large_compound_key_maps_scale_like_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("map-scaling");
    let script = dir.join("driver.escript");
    let mut bytes = b"#!/usr/bin/env escript\n%%\n%%! -noshell\n".to_vec();
    bytes.extend_from_slice(dreamvm_test_support::fixtures::fixture_bytes(
        "dream_map_scaling_probe",
    ));
    std::fs::write(&script, bytes).expect("write compiled map scaling driver");

    let otp = run_otp_escript(&otp_root, &script, &[]);
    let mut cmd = Command::new(dream_bin());
    cmd.arg("escript")
        .arg(&script)
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off");
    let run = run_bounded(cmd, DREAM_BUDGET);
    let dream = format!("{}{}", run.stdout, run.stderr);
    assert!(
        !run.timed_out,
        "DREAM took more than {DREAM_BUDGET:?} on map operations OTP finishes at once; \
         partial output:\n{dream}"
    );
    let otp_lines = result_lines(&otp);
    let dream_lines = result_lines(&dream);
    assert_eq!(otp_lines.len(), 16, "OTP probe did not complete:\n{otp}");
    assert_result_lines_match(
        &dream_lines,
        &otp_lines,
        &dream,
        "large compound-key map operations",
    );
}
