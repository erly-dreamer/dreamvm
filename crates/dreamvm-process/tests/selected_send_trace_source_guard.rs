//! Structural guard for selected BEAM-send source and trace ownership.

#![cfg(feature = "term-heap-kernel-migration")]

const INBOX: &str = include_str!("../src/inbox.rs");
const PROCESS: &str = include_str!("../src/process.rs");
const RESIDENT_OPS: &str = include_str!("../src/resident_ops.rs");

#[test]
fn authored_ordinary_and_resolved_seq_targets_stay_distinct_and_rootless() {
    let ordinary = item_body(INBOX, "pub enum ResidentSendTraceTarget {");
    for marker in [
        "Pid(dreamvm_term::Pid)",
        "Alias(dreamvm_term::Ref)",
        "Port(dreamvm_term::Port)",
        "Registered(erly_symbols::Atom)",
        "RegisteredAtNode {",
    ] {
        assert!(
            ordinary.contains(marker),
            "missing ordinary target {marker}"
        );
    }
    let sequential = item_body(INBOX, "pub enum ResidentSeqTraceSendReceiver {");
    for marker in [
        "Pid(dreamvm_term::Pid)",
        "Alias(dreamvm_term::Ref)",
        "Port(dreamvm_term::Port)",
        "RegisteredAtNode {",
    ] {
        assert!(
            sequential.contains(marker),
            "missing sequential receiver {marker}"
        );
    }
    assert!(
        !sequential.contains("Registered(erly_symbols::Atom)"),
        "a successful local registered send reports its resolved receiver"
    );
    let recipe = item_body(INBOX, "pub struct ResidentSeqTraceSendRecipe {");
    assert!(recipe.contains("receiver: ResidentSeqTraceSendReceiver"));
    assert!(!recipe.contains("receiver: ResidentSendTraceTarget"));
}

#[test]
fn bounded_send_effect_distinguishes_receiver_drop_from_pre_delivery_stop() {
    let effect = item_body(RESIDENT_OPS, "pub enum ResidentSendSeqTraceEffect {");
    assert!(effect.contains("AdvanceAndEmit"));
    assert!(effect.contains("SuppressBeforeDelivery"));
    let start = item_body(
        RESIDENT_OPS,
        "pub fn start_exact_resident_send_source_detach(",
    );
    assert!(start.contains("seq_trace_effect: ResidentSendSeqTraceEffect"));
    assert!(start.contains("let include_seq_trace = seq_trace_effect.advances()"));
    assert!(start.contains("prepared_token = include_seq_trace"));
    assert!(PROCESS.contains("receiver_dropped_alias_effect_still_advances_and_emits_seq_trace"));
    assert!(PROCESS.contains("no_delivery_send_detach_neither_advances_nor_emits_seq_trace"));
}

#[test]
fn arbitrary_authored_target_uses_one_named_inventoried_source() {
    let source = item_body(
        RESIDENT_OPS,
        "pub struct ResidentSendAuthoredTargetSource {",
    );
    assert!(source.contains("word: ExecutionWord"));
    let start = item_body(
        RESIDENT_OPS,
        "pub fn start_exact_resident_send_source_detach(",
    );
    assert!(start.contains("authored_trace_target: Option<ResidentSendAuthoredTargetSource>"));
    assert!(start.contains("roots.extend(std::iter::repeat_n("));
    assert!(start.contains("target.word"));
    assert!(start.contains("authored_trace_target_count"));
    let sources = item_body(RESIDENT_OPS, "pub struct ResidentSendSources {");
    assert!(sources.contains("authored_trace_targets: Vec<OwnedTerm>"));
    let recipe = item_body(INBOX, "impl ResidentSendTraceRecipe {");
    assert!(recipe.contains("pub fn with_owned_target("));
    assert!(recipe.contains("ResidentSendTraceRecipeTarget::Owned(target)"));
    assert!(INBOX.contains(
        "None => builder.existing(\n                    roots\n                        .get(1)"
    ));
    assert!(PROCESS.contains("invalid_send_target_detaches_as_one_named_authored_source"));
}

#[test]
fn port_send_sources_share_the_bounded_detach_without_a_delivery_token() {
    let start = item_body(
        RESIDENT_OPS,
        "pub fn start_exact_resident_port_send_source_detach(",
    );
    assert!(start.contains("project_command_data: bool"));
    assert!(start.contains("include_message_return: bool"));
    assert_eq!(start.matches(".project_tuple_element_into(").count(), 2);
    assert!(start.contains("roots.push(data)"));
    assert!(start.contains("roots.push(message)"));
    assert!(start.contains("prepared.fanout_parts().0"));

    let sources = item_body(RESIDENT_OPS, "pub struct ResidentSendSources {");
    assert!(sources.contains("port_return_message: Option<OwnedTerm>"));
    let terminal = item_body(RESIDENT_OPS, "pub fn into_port_parts(");
    assert!(terminal.contains("Option<OwnedTerm>"));
    assert!(terminal.contains("ResidentSendFinishedPayload::Port(command)"));
    assert!(terminal.contains("authored_trace_targets.is_empty()"));
}

fn item_body<'a>(source: &'a str, marker: &str) -> &'a str {
    let start = source
        .find(marker)
        .unwrap_or_else(|| panic!("missing source marker {marker}"));
    let tail = &source[start..];
    let open = tail
        .find('{')
        .unwrap_or_else(|| panic!("source marker {marker} has no body"));
    let mut depth = 0usize;
    for (offset, byte) in tail[open..].bytes().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return &tail[..open + offset + 1];
                }
            }
            _ => {}
        }
    }
    panic!("source marker {marker} has no closing brace")
}
