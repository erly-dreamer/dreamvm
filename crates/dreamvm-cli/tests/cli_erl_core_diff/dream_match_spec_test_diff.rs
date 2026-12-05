//! Differential test for `erlang:match_spec_test/3` (and `ets:test_ms/2`, which
//! calls it): the lint messages OTP's match-spec compiler produces, the flags,
//! and a run of the spec that lints clean, for the table and trace dialects.
//!
//! The probe is committed bytecode (`sources/match_spec_test_probe.erl`) run by
//! the `dreamvm` binary and OTP's own `erl`; the assertion is that DREAM's stdout
//! equals OTP's, line for line, including each diagnostic's exact text and
//! order, after the probe's explicit normalization of the map rows (whose
//! iteration order is unspecified: their result value is sorted, and map
//! error diagnostics are sorted before printing).
//!
//! Skips when the mise-pinned OTP is not installed.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::{Command, Stdio};

/// The `key=value` probe lines a runtime printed.
fn probe_lines(command: &mut Command) -> String {
    let out = command
        .stdin(Stdio::null())
        .output()
        .expect("spawn probe runtime");
    support::tagged_lines(&String::from_utf8_lossy(&out.stdout), '=')
        .into_iter()
        .map(|line| line + "\n")
        .collect()
}

/// Runs the staged probe in `dir` under `command`, an `erl` or a `dreamvm erl`.
fn run_probe(mut command: Command, dir: &Path) -> String {
    command
        .args(["-noshell", "-pa"])
        .arg(dir)
        .args(["-eval", "match_spec_test_probe:main([]), halt()."]);
    probe_lines(&mut command)
}

/// Compares the two runtimes probe by probe, so a failure names every divergent row.
fn assert_same(otp: &str, dream: &str) {
    let (otp_lines, dream_lines): (Vec<&str>, Vec<&str>) =
        (otp.lines().collect(), dream.lines().collect());
    let mut diverged = Vec::new();
    for (i, o) in otp_lines.iter().enumerate() {
        match dream_lines.get(i) {
            Some(d) if d == o => {}
            Some(d) => diverged.push(format!("OTP:   {o}\nDREAM: {d}")),
            None => diverged.push(format!("OTP:   {o}\nDREAM: <missing>")),
        }
    }
    assert!(
        diverged.is_empty() && otp_lines.len() == dream_lines.len(),
        "DREAM match_spec_test diverged from OTP-29 on {} of {} probes:\n{}",
        diverged.len(),
        otp_lines.len(),
        diverged.join("\n\n")
    );
}

#[test]
fn match_spec_test_matches_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: dream_match_spec_test_diff requires mise-pinned OTP");
        return;
    };
    let dir = support::tempdir("match-spec-test");
    std::fs::write(
        dir.join("match_spec_test_probe.beam"),
        dreamvm_test_support::fixtures::fixture_bytes("match_spec_test_probe"),
    )
    .expect("stage committed match_spec_test probe bytecode");

    let otp = run_probe(Command::new(support::tool_bin(&otp_root, "erl")), &dir);
    // Sanity: the oracle ran the whole battery and exercised every outcome.
    assert!(
        otp.contains("shape_001={error,[{error,<<\"Match programs are not in a list.\">>}]}\n")
            && otp.contains("table_ok_001={ok,x,[],[]}\n")
            && otp.contains("apply_forms=")
            && otp.contains("sparse_001="),
        "OTP sanity: the probe battery did not run; got:\n{otp}"
    );

    let mut dream = Command::new(support::dream_bin());
    dream
        .arg("erl")
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off");
    let dream = run_probe(dream, &dir);
    assert_same(&otp, &dream);
}
