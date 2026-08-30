//! Source contract for selected inbound exit ownership.

#![cfg(feature = "term-heap-kernel-migration")]

const ROUTER: &str = include_str!("../src/router.rs");
const EVENTS: &str = include_str!("../../dreamvm-resources/src/dist_inbox.rs");
const TRANSPORT: &str = include_str!("../../dreamvm-resources/src/cross_sched.rs");

#[test]
fn every_selected_exit_producer_uses_the_compiled_carrier() {
    for arm in [
        "DistMessage::Exit {",
        "DistMessage::Exit2 {",
        "DistMessage::PayloadExit {",
        "DistMessage::PayloadExit2 {",
        "DistMessage::MonitorPExit {",
        "DistMessage::PayloadMonitorPExit {",
        "DistMessage::AltactSigSend {",
    ] {
        assert!(ROUTER.contains(arm), "missing distribution arm {arm}");
    }
    assert!(ROUTER.contains("fn compile_selected_exit_reason("));
    assert!(ROUTER.contains("fn compile_selected_exit_envelope("));
    assert!(ROUTER.contains("SelectedEtfExitEnvelope::new(reason, trace_token)"));
    assert!(ROUTER.contains("SelectedEtfExitReason::Normal"));
    assert!(ROUTER.contains("SelectedEtfExitReason::Kill"));
}

#[test]
fn selected_exit_storage_exposes_no_legacy_term_owner() {
    for required in [
        "pub enum SelectedEtfExitReason",
        "Abnormal(Arc<dreamvm_etf::SelectedEtfTermBuildRecipe>)",
        "pub struct SelectedEtfExitEnvelope",
        "trace_token: Option<SelectedEtfSeqTraceToken>",
    ] {
        assert!(
            TRANSPORT.contains(required),
            "missing carrier law: {required}"
        );
    }
    let selected_exit = EVENTS
        .split("Exit {")
        .nth(1)
        .and_then(|tail| tail.split("Link {").next())
        .expect("selected exit event source");
    assert!(selected_exit.contains("envelope: SelectedEtfExitEnvelope"));
    assert!(selected_exit.contains("#[cfg(not(feature = \"term-heap-kernel-migration\"))]"));
}
