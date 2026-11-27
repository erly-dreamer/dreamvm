//! Raw file handles remain usable after persistent-term and ETS diagnostics.
#[allow(unused_imports)]
use crate::support;

use std::process::Command;
use std::time::Duration;
use support::{assert_result_lines_match, dream_bin, otp_root, result_lines, tempdir, tool_bin};

#[test]
fn raw_file_table_diagnostics_match_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("resource-table-diagnostics");
    let script = dir.join("driver.escript");
    let mut bytes = b"#!/usr/bin/env escript\n%%\n%%! -noshell +S 1\n".to_vec();
    bytes.extend_from_slice(dreamvm_test_support::fixtures::fixture_bytes(
        "resource_table_diagnostics",
    ));
    std::fs::write(&script, bytes).expect("write committed BEAM driver");
    let run = |dream: bool| {
        let mut command = if dream {
            let mut command = Command::new(dream_bin());
            command.arg("escript");
            command
        } else {
            Command::new(tool_bin(&otp_root, "escript"))
        };
        command
            .arg(&script)
            .current_dir(&dir)
            .env("DREAMVM_OTP_ROOT", &otp_root)
            .env("RUST_LOG", "off");
        let output = support::output_bounded(&mut command, Duration::from_secs(15));
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.status.success(), "table diagnostics failed: {text}");
        text
    };
    let otp = run(false);
    let dream = run(true);
    let expected = result_lines(&otp);
    assert_eq!(
        expected.len(),
        2,
        "both OTP table scenarios complete: {otp}"
    );
    assert_result_lines_match(
        &result_lines(&dream),
        &expected,
        &dream,
        "resource table diagnostics",
    );
}
