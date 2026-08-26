//! Source guards for the selected owned-message transport boundary.

#![cfg(feature = "term-heap-kernel-migration")]

use std::fs;
use std::path::Path;

fn resource_source(name: &str) -> String {
    fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join(name))
        .unwrap_or_else(|error| panic!("failed to read resources source {name}: {error}"))
}

fn declaration_body<'source>(source: &'source str, declaration: &str) -> &'source str {
    let start = source
        .find(declaration)
        .unwrap_or_else(|| panic!("missing declaration: {declaration}"));
    let body_start = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .expect("declaration body must open");
    let mut depth = 0usize;
    for (offset, byte) in source.as_bytes()[body_start..].iter().enumerate() {
        match *byte {
            b'{' => depth += 1,
            b'}' => {
                depth = depth.checked_sub(1).expect("declaration braces balance");
                if depth == 0 {
                    return &source[start..body_start + offset + 1];
                }
            }
            _ => {}
        }
    }
    panic!("declaration body must close: {declaration}")
}

#[test]
fn selected_carriers_retain_owned_payloads_and_typed_identity_only() {
    let cross = resource_source("cross_sched.rs");
    let envelope = declaration_body(&cross, "pub struct OwnedMessageEnvelope");
    assert!(envelope.contains("payload: OwnedMessagePayload"));
    assert!(envelope.contains("token: StagedToken"));
    assert!(envelope.contains("priority: bool"));
    for forbidden in [
        "payload: OffHeapTerm",
        "payload: ExecutionWord",
        "payload: Term",
        "*const",
        "*mut",
    ] {
        assert!(
            !envelope.contains(forbidden),
            "owned message envelope retains forbidden storage: {forbidden}"
        );
    }

    let recipe = declaration_body(&cross, "pub enum OwnedMessageBuildRecipe");
    for required in [
        "SocketRegistry",
        "SocketSelect",
        "InetAsync",
        "PrimTtySelect",
    ] {
        assert!(recipe.contains(required));
    }
    for forbidden in ["OffHeapTerm", "ExecutionWord", "Term,"] {
        assert!(
            !recipe.contains(forbidden),
            "native message recipe retains forbidden storage: {forbidden}"
        );
    }

    let token = declaration_body(&cross, "pub struct OwnedSeqTraceToken");
    assert!(token.contains("label: OwnedTerm"));
    assert!(token.contains("sender: Option<Pid>"));
    for forbidden in [
        "label: OffHeapTerm",
        "label: ExecutionWord",
        "label: Term",
        "*const",
        "*mut",
    ] {
        assert!(
            !token.contains(forbidden),
            "owned sequence token retains forbidden storage: {forbidden}"
        );
    }

    assert_eq!(
        cross.matches(
            "#[cfg(feature = \"term-heap-kernel-migration\")]\n        message: OwnedMessageEnvelope,"
        )
        .count(),
        1,
        "selected cross-scheduler Send must have one owned message field"
    );
}

#[test]
fn distribution_and_native_message_slots_have_no_selected_legacy_bridge() {
    let cross = resource_source("cross_sched.rs");
    let dist = resource_source("dist_inbox.rs");
    assert_eq!(
        dist.matches(
            "#[cfg(feature = \"term-heap-kernel-migration\")]\n        message: OwnedMessageEnvelope,"
        )
        .count(),
        3,
        "Send, RegSend, and AliasSend must each retain one selected owner"
    );

    let native = resource_source("native_message_inbox.rs");
    for declaration in ["pub struct PidMessage", "pub struct RegisteredMessage"] {
        let body = declaration_body(&native, declaration);
        assert!(body.contains("message: OwnedMessageEnvelope"));
        assert!(body.contains("cfg(not(feature = \"term-heap-kernel-migration\"))"));
    }

    for source in [&cross, &dist, &native] {
        assert!(
            !source.contains("into_term()"),
            "selected lower transport source must not materialize a legacy term"
        );
    }
}
