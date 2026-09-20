//! Source contract for the selected bounded distribution-send encoder.

fn between<'source>(source: &'source str, start: &str, end: &str) -> &'source str {
    let start = source.find(start).expect("guard start marker");
    let tail = &source[start..];
    let end = tail.find(end).expect("guard end marker");
    &tail[..end]
}

fn feature_body<'source>(manifest: &'source str, feature: &str) -> &'source str {
    manifest
        .split(&format!("{feature} = ["))
        .nth(1)
        .unwrap_or_else(|| panic!("missing {feature} feature"))
        .split(']')
        .next()
        .expect("feature body closes")
}

fn preceding_attributes<'source>(source: &'source str, item: &str) -> &'source str {
    let item = source.find(item).expect("guard item marker");
    let prefix = &source[..item];
    let start = prefix.rfind("\n\n").map_or(0, |offset| offset + 2);
    &source[start..item]
}

#[test]
fn selected_node_closes_every_feature_split_composition_layer() {
    let node = include_str!("../Cargo.toml");
    assert!(!node.contains("dreamvm-test ="));
    let node_selected = feature_body(node, "term-heap-kernel-migration");
    for dependency in [
        "dreamvm-bif-erlang",
        "dreamvm-distribution",
        "dreamvm-error",
        "dreamvm-host-runtime",
        "dreamvm-node-substrate",
        "dreamvm-process",
        "dreamvm-resources",
        "dreamvm-sched",
        "dreamvm-term",
    ] {
        assert!(
            node_selected.contains(&format!("{dependency}/term-heap-kernel-migration")),
            "selected node omits {dependency} feature forwarding"
        );
    }

    let host = include_str!("../../dreamvm-host-runtime/Cargo.toml");
    let host_selected = feature_body(host, "term-heap-kernel-migration");
    for dependency in [
        "dreamvm",
        "dreamvm-bif-os-mon",
        "dreamvm-bif-traits",
        "dreamvm-code-server",
        "dreamvm-etf",
        "dreamvm-ets",
        "dreamvm-fiber",
        "dreamvm-logging",
        "dreamvm-messaging",
        "dreamvm-nif",
        "dreamvm-node-substrate",
        "dreamvm-process",
        "dreamvm-resources",
        "dreamvm-rust-process",
        "dreamvm-sched",
        "dreamvm-term",
    ] {
        assert!(
            host_selected.contains(&format!("{dependency}/term-heap-kernel-migration")),
            "selected host runtime omits {dependency} feature forwarding"
        );
    }
}

#[test]
fn selected_send_retains_one_bounded_fifo_head_across_drive_calls() {
    let driver = include_str!("../src/driver.rs");
    let head = between(
        driver,
        "enum SelectedDistSendStage {",
        "/// One scheduler's outbound distribution sends",
    );
    for state in [
        "Initial {",
        "EncodingMessage {",
        "EncodingTokenLabel {",
        "Encoded {",
        "FrameSource {",
        "Prepared {",
        "Installed {",
    ] {
        assert!(head.contains(state), "missing durable state {state}");
    }
    assert!(head.contains("SelectedOwnedEtfEncodeSession::new_with_wire_limit"));
    assert!(head.contains("session.resume(SELECTED_DIST_ETF_WORK_BUDGET)"));
    assert!(head.contains("SelectedOwnedEtfEncodeProgress::NeedCapacity"));
    assert!(head.contains("session.reserve_work_capacity(required)"));
    assert!(head.contains("SelectedOwnedEtfEncodeProgress::Ready"));
    assert!(head.contains("PreencodedEtfTerm::try_from_chunks"));
    assert!(head.contains("PreencodedEtfTerm::try_from_wrapped_chunks"));
    assert!(head.contains("node.prepare_selected_dist_send"));
    assert!(head.contains("node.commit_selected_dist_send"));
    assert!(head.contains("node.selected_dist_send_installed_pending"));
    assert!(!head.contains("tokio::task::yield_now"));
    assert!(!head.contains("block_on"));
    assert!(!head.contains("erly_etf::Term"));
    assert!(!head.contains("OffHeapTerm"));
    assert!(!head.contains("owned_to_etf"));

    let drive_head = between(head, "let next = match stage {", "self.stage = Some(next)");
    let initial = between(
        drive_head,
        "SelectedDistSendStage::Initial { message, token }",
        "SelectedDistSendStage::EncodingMessage",
    );
    assert!(initial.contains("retire_selected_dist_initial(message, Some(token))"));
    assert!(!initial.contains("return SelectedDistHeadDrive::Pending(self)"));

    for capacity in [
        between(
            drive_head,
            "\n            SelectedDistSendStage::EncodingMessage {",
            "\n            SelectedDistSendStage::EncodingTokenLabel {",
        ),
        between(
            drive_head,
            "\n            SelectedDistSendStage::EncodingTokenLabel {",
            "\n            SelectedDistSendStage::Encoded {",
        ),
    ] {
        assert!(capacity.contains("session.reserve_work_capacity(required).is_err()"));
        assert!(capacity.contains("return SelectedDistHeadDrive::Complete"));
    }
}

#[test]
fn installed_prepared_head_blocks_later_operation_families_until_adapter_drain() {
    let driver = include_str!("../src/driver.rs");
    let installed = between(
        driver,
        "SelectedDistSendStage::Installed { peer } =>",
        "self.stage = Some(next)",
    );
    assert!(installed.contains("node.selected_dist_send_installed_pending(&peer)"));
    assert!(installed.contains("SelectedDistHeadDrive::Complete"));

    let drive = between(
        driver,
        "async fn drive_scheduler_once_with_read_policy(",
        "async fn pump_scheduler_until",
    );
    let first_gate = drive
        .find("let admit_new_outbound = !self.selected_dist_outbound_pending()")
        .expect("earlier operation-family cutoff");
    let selected_drive = drive[first_gate..]
        .find("self.drive_selected_dist_send_once(scheduler)")
        .map(|offset| first_gate + offset)
        .expect("selected head advances once");
    let later_gate = drive[selected_drive..]
        .find("let admit_later_outbound = !self.selected_dist_outbound_pending()")
        .map(|offset| selected_drive + offset)
        .expect("later operation-family cutoff");
    assert!(first_gate < selected_drive && selected_drive < later_gate);
}

#[test]
fn selected_fifo_publishes_one_irreversible_hook_per_admission() {
    let driver = include_str!("../src/driver.rs");
    let one_shot_source = include_str!("../src/selected_publication.rs");
    let one_shot = between(
        one_shot_source,
        "fn publish_one_deferred<T, E>(",
        "#[cfg(test)]",
    );
    assert!(one_shot.contains("first.next().or_else(|| second.next())"));
    assert!(one_shot.contains("catch_unwind"));

    let publication = between(
        driver,
        "fn publish_one_magic_reference(",
        "fn retire_selected_owned(",
    );
    assert!(publication.contains("message_saves"));
    assert!(publication.contains("token_saves"));
    assert!(publication.contains("DeferredMagicReferenceSave::publish"));
    assert!(publication.contains("SelectedDistPublicationFailure::More"));

    let terminal = between(
        driver,
        "SelectedDistPublicationFailure::Terminal { incident }",
        "Failure::Installed(error)",
    );
    assert!(terminal.contains("drop(frame)"));
    assert!(terminal.contains("retained.retire()"));
    assert!(terminal.contains("return SelectedDistHeadDrive::Complete"));

    let head = between(
        driver,
        "impl SelectedDistSendHead {",
        "impl SelectedDistSpawnHead {",
    );
    let installed = between(
        head,
        "Failure::Installed(error) =>",
        "SelectedDistSendStage::Installed { peer } =>",
    );
    assert!(installed.contains("scheduler.dist_inbox_sender()"));
    assert!(installed.contains("node.fail_uncertain_connection(&peer, &inbox)"));
    assert!(installed.contains("retained.retire()"));
    assert!(installed.contains("complete_off_vm_failure(scheduler, \"noconnection\")"));
}

#[test]
fn selected_ingress_never_loops_a_batch_to_completion() {
    let driver = include_str!("../src/driver.rs");
    let flush = between(
        driver,
        "pub(crate) fn flush_dist_sends(\n    node: &mut DreamNode,\n    pending: Vec<DetachedOwnedDistSend>",
        "#[cfg(all(test, not(feature = \"term-heap-kernel-migration\")))]",
    );
    assert!(flush.contains("selected_dist_send_ingress = Some(pending.into_iter())"));
    assert!(flush.contains("std::future::ready(())"));
    assert!(!flush.contains("async fn"));
    assert!(!flush.contains(".await"));
    assert!(!flush.contains("for send in pending"));
    assert!(!flush.contains("while"));
    assert!(!flush.contains("block_on"));
    assert!(!flush.contains("send_preencoded_owned"));

    let head = between(
        driver,
        "impl SelectedDistSendHead {",
        "impl SelectedDistSpawnHead {",
    );
    assert_eq!(head.matches("node.commit_selected_dist_send").count(), 1);
}

#[test]
fn selected_node_has_no_direct_preencoded_transport_bypass() {
    let node = include_str!("../src/node.rs");
    assert!(!node.contains("pub async fn send_preencoded_owned("));
    assert!(!node.contains("pub async fn send_preencoded_alias_owned("));
    for raw_method in [
        "pub async fn send(\n",
        "pub async fn send_reg(\n",
        "pub async fn send_alias(",
    ] {
        assert!(
            preceding_attributes(node, raw_method)
                .contains("#[cfg(not(feature = \"term-heap-kernel-migration\"))]"),
            "selected node still exposes raw method {raw_method}"
        );
    }
    assert!(node.contains("pub(crate) fn prepare_selected_dist_send("));
    assert!(node.contains("pub(crate) fn commit_selected_dist_send<"));

    let connection = include_str!("../../dreamvm-distribution/src/client.rs");
    for raw_method in [
        "pub async fn send_term(\n",
        "pub async fn send_preencoded_term(\n",
        "pub async fn send_alias(\n",
        "pub async fn send_preencoded_alias(\n",
        "enum AliasSendForm {",
        "fn choose_alias_send_form(flags: DFlags)",
        "pub async fn send(\n",
    ] {
        assert!(
            preceding_attributes(connection, raw_method)
                .contains("#[cfg(not(feature = \"term-heap-kernel-migration\"))]"),
            "selected connection still exposes raw alias method {raw_method}"
        );
    }
    assert!(connection.contains("pub fn prepare_selected_preencoded_send("));

    let driver = include_str!("../src/driver.rs");
    assert!(
        preceding_attributes(driver, "pub(crate) async fn flush_dist_sends(\n")
            .contains("#[cfg(not(feature = \"term-heap-kernel-migration\"))]")
    );
    assert!(driver.contains("impl SelectedDistSendHead"));
    assert!(driver.contains("node.prepare_selected_dist_send"));
    assert!(driver.contains("node.commit_selected_dist_send"));
}

#[test]
fn selected_destination_matrix_and_publication_order_are_complete() {
    let kernel = include_str!("../../dreamvm-sched/src/process_kernel.rs");
    let destination = between(
        kernel,
        "fn prepare_selected_send_destination_in(",
        "/// Result of settling one rootless selected `exception_from` event.",
    );
    for required in [
        "PendingResidentSendTarget::Pid(pid)",
        "Destination::LocalPid",
        "DistSendTarget::Pid {",
        "Destination::Remote { admission }",
        "PendingResidentSendTarget::Alias(alias)",
        "DistSendTarget::AliasRef",
        "Destination::LocalAlias",
        "Destination::ChannelAlias",
        "PendingResidentSendTarget::RemoteRegistered",
        "DistSendTarget::RegName",
    ] {
        assert!(
            destination.contains(required),
            "missing destination row {required}"
        );
    }
    assert!(destination.contains("priority: policy.priority"));

    let settlement = between(
        kernel,
        "fn settle_rust_host_selected_send_in(",
        "fn finish_prepared_selected_send(",
    );
    let ordinary = settlement
        .find("let mut ordinary = ordinary.into_iter()")
        .expect("ordinary trace commit loop");
    let sequential = settlement[ordinary..]
        .find("if let Some(event) = seq_trace")
        .map(|offset| ordinary + offset)
        .expect("sequential trace commit");
    let payload = settlement[sequential..]
        .find("match payload")
        .map(|offset| sequential + offset)
        .expect("payload commit");
    assert!(ordinary < sequential && sequential < payload);
    assert!(settlement.contains("PendingResidentSendPayload::Remote { admission, payload }"));
    assert!(settlement.contains("commit_owned_dist_send(admission, payload)"));

    let driver = include_str!("../src/driver.rs");
    let target = between(
        driver,
        "fn selected_dist_wire_target(",
        "fn selected_dist_i64_wire_len(",
    );
    assert!(target.contains("DistSendTarget::RegName"));
    assert!(target.contains("priority,"));
    assert!(target.contains("PreparedDistSendTarget::RegName"));
    assert!(target.contains("priority: *priority"));
}
