//! `dreamvm inspect crashdump` over real CBOR and OTP text dumps.

#[allow(unused_imports)]
use crate::support;

use predicates::prelude::*;
use support::cli::dreamvm_cli;

// ---------------------------------------------------------------------------
// `crashdump` subcommand (v0.5 Z2)
// ---------------------------------------------------------------------------

const PINNED_OTP_MINIMAL_DUMP: &[u8] =
    include_bytes!("../../../erly-crashdump/tests/fixtures/minimal.dump");

/// Write a real CBOR crashdump (via the shared `dreamvm_host_runtime::logging::crashdump` writer) to a
/// fresh temp file and return its path. Using the production writer keeps the
/// CLI test honest end-to-end: it reads exactly what the VM would write.
fn write_temp_crashdump() -> support::TempFile {
    use dreamvm_host_runtime::logging::crashdump::{CrashDump, ProcessInfo, write_crashdump};
    let mut dump = CrashDump::new(
        "Received SIGUSR1",
        "2026-05-29T12:34:56Z",
        "DREAM 0.5.0 [erts-dream] [64-bit]",
    );
    dump.processes = vec![ProcessInfo {
        pid: "<0.42.0>".to_string(),
        registered_name: Some("acceptance_counter".to_string()),
        state: "Running".to_string(),
        spawned_as: Some("acceptance:init/1".to_string()),
        current_function: Some("acceptance:loop/1".to_string()),
        reductions: Some(987_654),
        stack_heap_words: Some(2_584),
        message_queue_len: Some(3),
    }];

    let path = support::tempfile("cli-crashdump", ".cbor", b"");
    let f = std::fs::File::create(&path).expect("create temp crashdump");
    write_crashdump(&dump, f).expect("write crashdump");
    path
}

#[test]
fn crashdump_reads_real_cbor_and_prints_json() {
    let path = write_temp_crashdump();
    dreamvm_cli()
        .args(["inspect", "crashdump", path.to_str().unwrap()])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"magic\""))
        .stdout(predicate::str::contains("DREAMVM_CRASHDUMP"))
        .stdout(predicate::str::contains("Received SIGUSR1"))
        .stdout(predicate::str::contains("acceptance_counter"));
}

#[test]
fn crashdump_reads_real_otp_text_and_preserves_quoted_atom_names() {
    let source = std::str::from_utf8(PINNED_OTP_MINIMAL_DUMP).expect("UTF-8 OTP fixture");
    assert!(
        source.contains("\n'X'\n"),
        "fixture must carry a quoted atom"
    );
    assert!(
        source.contains("\n'\\\\'\n"),
        "fixture must carry an escaped-backslash atom"
    );
    let path = support::tempfile("cli-otp-crashdump", ".dump", PINNED_OTP_MINIMAL_DUMP);

    let assertion = dreamvm_cli()
        .args(["inspect", "crashdump", path.to_str().unwrap()])
        .assert()
        .success();
    let json: serde_json::Value =
        serde_json::from_slice(&assertion.get_output().stdout).expect("CLI JSON output");
    let atoms = json["atoms"]["atoms"]
        .as_array()
        .expect("serialized OTP atom table");
    assert!(atoms.iter().any(|atom| atom == "X"));
    assert!(atoms.iter().any(|atom| atom == "\\"));
    assert!(!atoms.iter().any(|atom| atom == "X'"));
    assert!(!atoms.iter().any(|atom| atom == "\\\\'"));
}

#[test]
fn crashdump_on_non_crashdump_file_is_a_bad_dump_error() {
    // A file that is not a DREAM crashdump (plain text) exits 3, not a panic.
    let path = support::tempfile("cli-notdump", ".bin", b"this is not cbor");
    dreamvm_cli()
        .args(["inspect", "crashdump", path.to_str().unwrap()])
        .assert()
        .code(3)
        .stderr(predicate::str::contains("could not be decoded"));
}

#[test]
fn crashdump_on_missing_file_is_a_usage_error() {
    dreamvm_cli()
        .args(["inspect", "crashdump", "/nonexistent/path/to/dream.cbor"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("cannot read"));
}

#[test]
fn crashdump_query_supports_summary_and_section_tiers() {
    let path = write_temp_crashdump();
    let summary_out = dreamvm_cli()
        .args([
            "inspect",
            "crashdump",
            "query",
            path.to_str().unwrap(),
            "--tier",
            "summary",
        ])
        .assert()
        .success();
    let summary: serde_json::Value =
        serde_json::from_slice(&summary_out.get_output().stdout).expect("summary JSON");
    assert_eq!(summary["tier"], "summary");
    assert_eq!(summary["counts"]["processes"], 1);

    let sec_out = dreamvm_cli()
        .args([
            "inspect",
            "crashdump",
            "query",
            path.to_str().unwrap(),
            "--tier",
            "section",
            "--section",
            "processes",
        ])
        .assert()
        .success();
    let sec: serde_json::Value =
        serde_json::from_slice(&sec_out.get_output().stdout).expect("section JSON");
    assert_eq!(sec["tier"], "section");
    assert_eq!(sec["processes"][0]["registered_name"], "acceptance_counter");
}
