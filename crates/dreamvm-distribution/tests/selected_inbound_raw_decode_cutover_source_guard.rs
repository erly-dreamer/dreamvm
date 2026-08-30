//! Source contract for selected inbound distribution decode authority.

#![cfg(feature = "term-heap-kernel-migration")]

const ROUTER: &str = include_str!("../src/router.rs");
const EVENTS: &str = include_str!("../../dreamvm-resources/src/dist_inbox.rs");
const DRAIN: &str = include_str!("../../dreamvm-sched/src/run_loop/drain.rs");

fn preceding_attributes(source: &str, needle: &str) -> String {
    let offset = source.find(needle).expect("guarded item must exist");
    source[..offset]
        .lines()
        .rev()
        .take_while(|line| {
            let line = line.trim();
            line.is_empty() || line.starts_with("#[") || line.starts_with("///")
        })
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn raw_term_decode_helpers_are_default_only() {
    for helper in [
        "fn transfer_term(",
        "fn spawn_opts_to_etf(",
        "fn decode_inbound_payload(",
        "fn decode_optional_trace_token(",
        "fn decode_exit_reason(",
        "fn etf_to_dream_checked(",
        "fn malformed_exit_reason_dream_term(",
    ] {
        let attributes = preceding_attributes(ROUTER, helper);
        assert!(
            attributes.contains("#[cfg(not(feature = \"term-heap-kernel-migration\"))]"),
            "raw helper remains selected-visible: {helper}"
        );
    }
}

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
