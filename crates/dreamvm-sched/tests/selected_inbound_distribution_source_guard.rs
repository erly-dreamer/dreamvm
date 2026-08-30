//! Source guards for selected inbound distribution publication.

fn rust_item<'a>(source: &'a str, marker: &str) -> &'a str {
    let start = source
        .find(marker)
        .unwrap_or_else(|| panic!("missing Rust item: {marker}"));
    let body = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .unwrap_or_else(|| panic!("missing Rust item body: {marker}"));
    let mut depth = 0usize;
    for (offset, byte) in source[body..].bytes().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth = depth
                    .checked_sub(1)
                    .unwrap_or_else(|| panic!("unbalanced Rust item: {marker}"));
                if depth == 0 {
                    return &source[start..=body + offset];
                }
            }
            _ => {}
        }
    }
    panic!("unterminated Rust item: {marker}")
}

#[test]
fn selected_distribution_withdraws_and_restores_one_fifo_head() {
    let drain = include_str!("../src/run_loop/drain.rs");
    let entry = rust_item(drain, "pub(super) fn drain_dist_inbox(");
    for required in [
        "take_front()",
        "apply_selected_dist_event",
        "restore_front(event)",
    ] {
        assert!(entry.contains(required), "missing FIFO law: {required}");
    }

    let selected = rust_item(drain, "fn apply_selected_dist_event(");
    for required in [
        "DistEvent::Send",
        "DistEvent::RegSend",
        "DistEvent::AliasSend",
        "forward_dist_event_to_owner",
        "publish_selected_dist_message",
        "publish_selected_channel_alias_envelope",
        "gate_priority",
    ] {
        assert!(
            selected.contains(required),
            "missing selected route: {required}"
        );
    }
    assert!(!selected.contains("deliver_external_user"));
    assert!(!selected.contains("deliver_external_alias"));
    assert!(!selected.contains("OffHeapTerm"));
    assert!(!selected.contains(".into_term()"));

    let legacy_at = drain
        .find("pub fn apply_dist_events(")
        .expect("legacy batch applier remains for the default runtime");
    let cfg_at = drain[..legacy_at]
        .rfind("#[cfg(not(feature = \"term-heap-kernel-migration\"))]")
        .expect("legacy batch applier is default-only");
    assert!(legacy_at - cfg_at < 160);
}

#[test]
fn channel_alias_holds_destination_authority_through_owned_publication() {
    let kernel = include_str!("../src/process_kernel.rs");
    let publish = rust_item(
        kernel,
        "pub(crate) fn publish_selected_channel_alias_envelope(",
    );
    for required in [
        "reserve_selected_channel_alias(alias)",
        "OwnedMessagePayload::Etf(payload)",
        "payload.prepare_plan()",
        "ProcessHeap::build_off_vm_owned_plan",
        "drop(token)",
        "reservation.commit()",
        "sender.send_owned(owned)",
        "SelectedInboundChannelAliasPublication::Retry",
        "failure.is_postcommit()",
    ] {
        assert!(
            publish.contains(required),
            "missing channel publication law: {required}"
        );
    }
    assert!(!publish.contains("OffHeapTerm"));
    assert!(!publish.contains("Term::"));

    let reserve_at = publish
        .find("reserve_selected_channel_alias(alias)")
        .expect("the exact one-shot route is reserved");
    let build_at = publish
        .find("ProcessHeap::build_off_vm_owned_plan")
        .expect("the canonical payload builds under the zero-root terminal");
    let token_at = publish
        .rfind("drop(token)")
        .expect("the transported token retires before the external effect");
    let commit_at = publish
        .rfind("reservation.commit()")
        .expect("the reserved route commits once");
    let send_at = publish
        .find("sender.send_owned(owned)")
        .expect("only canonical owned payload reaches the channel");
    assert!(reserve_at < build_at);
    assert!(build_at < token_at && token_at < commit_at && commit_at < send_at);

    let drain = include_str!("../src/run_loop/drain.rs");
    let selected = rust_item(drain, "fn apply_selected_dist_event(");
    assert!(selected.contains("SelectedInboundChannelAliasPublication::Retry"));
    assert!(selected.contains("Err(event)"));
}

#[test]
fn payload_and_sequence_label_publish_as_one_destination_transaction() {
    let etf = include_str!("../../dreamvm-etf/src/selected_decode.rs");
    let pair = rust_item(etf, "pub fn prepare_mailbox_payload_and_label_plan(");
    assert_eq!(pair.matches("stage_value(builder)").count(), 2);
    assert!(pair.contains("builder.tuple(&[payload, label])"));
    assert!(pair.contains("builder.select_result(pair)"));

    let kernel = include_str!("../src/process_kernel.rs");
    let envelope = rust_item(kernel, "pub(crate) fn publish_selected_message_envelope(");
    for required in [
        "OwnedMessagePayload::Etf(payload), StagedToken::InstallEtf(token)",
        "prepare_mailbox_payload_and_label_plan",
        "InboxSeqTraceTokenMetadata::new",
        "SelectedMailboxPayload::BuildPair(plan)",
        "InboxMessageTokenPurpose::Install(metadata)",
    ] {
        assert!(
            envelope.contains(required),
            "missing pair adapter: {required}"
        );
    }
    assert!(!envelope.contains("OffHeapTerm"));

    let publication = rust_item(kernel, "fn publish_selected_mailbox_payload(");
    assert!(publication.contains("let output_count = 1 + usize::from(token_has_label)"));
    assert_eq!(publication.matches("reserve_message_insertion").count(), 2);
    assert_eq!(
        publication
            .matches("install_selected_built_mailbox_pair")
            .count(),
        2
    );
    assert_eq!(publication.matches("publish_reserved_messages").count(), 2);
    let reserve_at = publication
        .find("reserve_message_insertion")
        .expect("publication reserves the exact mailbox position");
    let install_at = publication
        .find("install_selected_built_mailbox_pair")
        .expect("publication installs the pair");
    let publish_at = publication
        .find("publish_reserved_messages")
        .expect("publication commits the reserved message");
    assert!(reserve_at < install_at && install_at < publish_at);

    let install = rust_item(kernel, "fn install_selected_built_mailbox_pair");
    assert!(install.contains("let output: &mut [ExecutionWord; 2]"));
    assert!(install.contains("heap_scope.prepare_term_build"));
    assert!(install.contains(".unpack_built_tuple_into(built, output)"));
}

#[test]
fn receiver_alias_authority_only_gates_metadata() {
    let resources = include_str!("../../dreamvm-resources/src/cross_sched.rs");
    let gate = rust_item(resources, "pub fn gate_priority(");
    assert!(gate.contains("self.priority &= allowed"));
    assert!(!gate.contains("self.payload.clone"));
    assert!(!gate.contains("self.token.clone"));
}
