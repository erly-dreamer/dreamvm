//! Source contract for selected inbound distribution decode authority.

#![cfg(feature = "term-heap-kernel-migration")]

const ROUTER: &str = include_str!("../src/router.rs");
const EVENTS: &str = include_str!("../../dreamvm-resources/src/dist_inbox.rs");
const DRAIN: &str = include_str!("../../dreamvm-sched/src/run_loop/drain.rs");

#[test]
fn every_selected_inbound_payload_family_has_one_typed_replacement() {
    for producer in [
        "fn compile_selected_etf_recipe(",
        "fn decode_selected_trace_token(",
        "fn compile_selected_message(",
        "fn compile_selected_exit_reason(",
        "fn compile_selected_exit_envelope(",
        "fn parse_selected_dist_spawn_options(",
    ] {
        assert!(ROUTER.contains(producer), "missing producer: {producer}");
    }
    for carrier in [
        "message: OwnedMessageEnvelope",
        "envelope: SelectedEtfExitEnvelope",
        "reason: SelectedEtfExitReason",
        "request: SelectedInboundDistSpawnRequest",
    ] {
        assert!(EVENTS.contains(carrier), "missing event carrier: {carrier}");
    }
    for consumer in [
        "DistEvent::Send { to, message }",
        "DistEvent::RegSend { to_name, message }",
        "DistEvent::AliasSend { alias, message }",
        "DistEvent::Exit {",
        "DistEvent::RegExit {",
        "DistEvent::AliasExit {",
        "DistEvent::MonitorPExit {",
        "DistEvent::SpawnRequest {",
    ] {
        assert!(
            DRAIN.contains(consumer),
            "missing selected consumer: {consumer}"
        );
    }
}

#[test]
fn malformed_exit_reason_is_a_bounded_canonical_selected_recipe() {
    let producer = ROUTER
        .split_once("fn compile_selected_exit_reason(")
        .expect("selected exit compiler")
        .1
        .split_once("fn compile_selected_exit_envelope(")
        .expect("selected exit compiler boundary")
        .0;
    assert!(producer.contains("compile_selected_etf_recipe(reason, atom_table, domain)?"));
    assert!(producer.contains("erly_symbols::Atom::known(\"error\")"));
    assert!(producer.contains("erly_symbols::Atom::known(\"malformed_reason\")"));
    assert!(producer.contains("compile_selected_etf_recipe(&malformed, atom_table, domain)?"));
}
