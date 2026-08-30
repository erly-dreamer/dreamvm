//! Source guard for deleting the retired `erlang:get_stacktrace/0` intercept.

#[test]
fn retired_get_stacktrace_has_no_interpreter_intercept() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");

    assert!(!interp.contains("fn try_intercept_get_stacktrace("));
    assert!(!interp.contains(".try_intercept_get_stacktrace("));
    assert!(interp.contains("pub caught_stacktrace:"));
    assert!(interp.contains("two-argument raise instruction"));
}

#[test]
fn removed_mfa_evidence_uses_committed_beam_and_pinned_otp() {
    let fixtures = include_str!("../../dreamvm-test-fixtures/src/lib.rs");
    let oracle = include_str!("selected_removed_get_stacktrace_oracle.rs");

    assert!(fixtures.contains("REMOVED_GET_STACKTRACE_PROBE_BEAM"));
    assert!(oracle.contains("fixture_bytes(FIXTURE)"));
    assert!(oracle.contains("spawn_activated_module"));
    assert!(oracle.contains("OtpInstallation::discover"));
    assert!(oracle.contains("assert_eq!(output, \"undef\\n\")"));
}
