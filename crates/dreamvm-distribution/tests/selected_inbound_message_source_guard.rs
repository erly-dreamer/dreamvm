//! Source contract for selected inbound message ownership.

#![cfg(feature = "term-heap-kernel-migration")]

const ROUTER: &str = include_str!("../src/router.rs");
const CLIENT: &str = include_str!("../src/client.rs");
const SERVER: &str = include_str!("../src/server.rs");

#[test]
fn every_message_target_compiles_the_same_selected_envelope() {
    for arm in [
        "DistMessage::Send {",
        "DistMessage::SendSender {",
        "DistMessage::RegSend {",
        "DistMessage::AliasSend {",
        "DistMessage::AltactSigSend {",
    ] {
        assert!(ROUTER.contains(arm), "missing distribution arm {arm}");
    }
    assert!(ROUTER.contains("fn compile_selected_message("));
    assert!(ROUTER.contains("OwnedMessageEnvelope::from_etf_recipe("));
    assert!(ROUTER.contains("StagedToken::InstallEtf("));
}

#[test]
fn selected_build_has_no_standalone_process_table_driver() {
    for source in [ROUTER, CLIENT, SERVER] {
        assert!(source.contains("#[cfg(not(feature = \"term-heap-kernel-migration\"))]"));
    }
    assert!(!ROUTER.contains(
        "#[cfg(feature = \"term-heap-kernel-migration\")]\npub fn apply_events_to_table",
    ));
    assert!(
        !CLIENT.contains("#[cfg(feature = \"term-heap-kernel-migration\")]\n    pub fn poll_all",)
    );
    assert!(
        !SERVER.contains("#[cfg(feature = \"term-heap-kernel-migration\")]\n    pub fn poll_all",)
    );
}
