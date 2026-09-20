//! Source contract for retiring the duplicate pg coordinator transport.

fn between<'source>(source: &'source str, start: &str, end: &str) -> &'source str {
    let start = source.find(start).expect("guard start marker");
    let tail = &source[start..];
    let end = tail.find(end).expect("guard end marker");
    &tail[..end]
}

fn preceding_attributes<'source>(source: &'source str, item: &str) -> &'source str {
    let item = source.find(item).expect("guard item marker");
    let prefix = &source[..item];
    let start = prefix.rfind("\n\n").map_or(0, |offset| offset + 2);
    &source[start..item]
}

#[test]
fn pg_has_one_outbound_registered_name_authority() {
    let command = include_str!("../../dreamvm-host-runtime/src/command.rs");
    let handle = include_str!("../../dreamvm-host-runtime/src/handle.rs");
    let node = include_str!("../src/node.rs");

    for retired in [
        "struct PgOutbound",
        "struct PgOutboundEvents",
        "send_pg_protocol",
        "flush_pg_outbound",
        "decode_pg_outbound_term",
        "pg_outbound",
    ] {
        assert!(!command.contains(retired));
        assert!(!handle.contains(retired));
        assert!(!node.contains(retired));
    }

    let task = include_str!("../../dreamvm-host-runtime/src/task.rs");
    let scope = between(
        task,
        "async fn create_scope(",
        "/// Spawn one scope's resident",
    );
    assert!(scope.contains("DreamSubstrateTx::with_self_pid"));
    assert!(scope.contains("PgHost::<HostMailbox>::with_pid"));

    let substrate = include_str!("../../dreamvm-node-substrate/src/lib.rs");
    let send = between(
        substrate,
        "fn send(&mut self, target: SendTarget, message: EtfTerm)",
        "fn monitor(&mut self",
    );
    assert!(send.contains("SendTarget::RemoteName { node, name }"));
    assert!(send.contains("SendDest::RemoteName { node, name }"));
    assert!(send.contains("self.push(HostOp::Send"));
    assert!(send.contains("from: self.send_from()"));
}

#[test]
fn selected_pg_scope_mailbox_moves_one_owned_source_to_the_host_task() {
    let task = include_str!("../../dreamvm-host-runtime/src/task.rs");
    let inbound = between(
        task,
        "pub(crate) struct ScopeInbound {",
        "/// The inbound bridge between every scope's resident process",
    );
    assert!(inbound.contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    message: PendingMessage<OffHeapTerm>"
    ));
    assert!(inbound.contains(
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    message: PendingMessage<OwnedTerm>"
    ));

    assert!(
        preceding_attributes(task, "fn handle_message(&mut self, msg: DreamTerm)")
            .contains("#[cfg(not(feature = \"term-heap-kernel-migration\"))]")
    );
    assert!(
        preceding_attributes(task, "fn handle_message_owned(&mut self, msg: OwnedTerm)")
            .contains("#[cfg(feature = \"term-heap-kernel-migration\")]")
    );
    let selected_callback = between(
        task,
        "fn handle_message_owned(&mut self, msg: OwnedTerm)",
        "/// Run the host event loop to completion.",
    );
    assert!(selected_callback.contains("message: self.pending.track(msg)"));
    assert!(selected_callback.contains("Vec::new()"));
    for retired in [
        "OffHeapTerm",
        "detach(",
        "DreamTerm",
        "dream_to_etf",
        ".as_term()",
    ] {
        assert!(
            !selected_callback.contains(retired),
            "selected PG scope callback retained raw authority: {retired}"
        );
    }

    let service = between(task, "fn service_inbound(", "async fn service_command(");
    assert!(service.contains("let term = message.into_inner();"));
    assert!(service.contains("let Ok(etf) = owned_to_etf(term)"));
    let down = service
        .find("decode_monitor_down(&etf)")
        .expect("DOWN route");
    let notification = service
        .find("notification_ref(&etf)")
        .expect("notification route");
    let peer = service
        .find("state.pg.handle_peer_message(&mut state.tx, &etf)")
        .expect("peer-protocol route");
    assert!(down < notification && notification < peer);

    let rust_host = include_str!("../../dreamvm-rust-process/src/host.rs");
    let selected_drive = between(
        rust_host,
        "fn drive_selected_with_residents(",
        "/// Convert a caught `handle_message` panic",
    );
    assert_eq!(
        selected_drive
            .matches("impl_ref.handle_message_owned(message)")
            .count(),
        2,
        "retained and freshly removed messages must use the owned callback"
    );
}

#[test]
fn selected_pg_send_uses_the_prepared_reg_name_fifo() {
    let node = include_str!("../src/node.rs");
    assert!(
        preceding_attributes(node, "pub async fn broadcast(\n")
            .contains("#[cfg(not(feature = \"term-heap-kernel-migration\"))]")
    );

    let connection = include_str!("../../dreamvm-distribution/src/client.rs");
    assert!(
        preceding_attributes(connection, "pub async fn send_reg(\n")
            .contains("#[cfg(not(feature = \"term-heap-kernel-migration\"))]")
    );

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

    let batch = between(
        driver,
        "impl PendingDistSendBatch {",
        "/// Scheduler-independent form of distributed-spawn link reconciliation.",
    );
    assert!(batch.contains("detach_owned_dist_sends"));
    assert!(batch.contains("term-heap-kernel-migration"));
}

#[test]
fn selected_reg_name_retry_retains_one_source_and_never_replays_installation() {
    let driver = include_str!("../src/driver.rs");
    let head = between(
        driver,
        "impl SelectedDistSendHead {",
        "impl SelectedDistSpawnHead {",
    );

    assert!(head.contains("Failure::BackpressureStorage { frame }"));
    assert!(head.contains("SelectedDistSendStage::Prepared"));
    assert!(head.contains("PreparedFrameAdmissionFailureKind::QueueBusy"));
    assert!(head.contains("SelectedDistPublicationFailure::More"));
    assert!(head.contains("SelectedDistSendStage::Installed { peer }"));
    assert!(head.contains("node.selected_dist_send_installed_pending(&peer)"));

    let no_connection = between(
        head,
        "Err(crate::node::SelectedNodePreparedCommitFailure::NoConnection",
        "Err(crate::node::SelectedNodePreparedCommitFailure::Peer",
    );
    assert!(no_connection.contains("drop(frame)"));
    assert!(no_connection.contains("retained.retire()"));
    assert!(no_connection.contains("SelectedDistHeadDrive::Complete"));

    let convergence = include_str!("pg_cross_node_convergence.rs");
    assert!(convergence.contains("SchedulerCommand::DriveNode"));
    assert!(convergence.contains("drive_scheduler_boot_once"));
    assert!(!convergence.contains("PendingDistSendBatch"));
    assert!(!convergence.contains("flush_dist_send_batch"));
    assert!(!convergence.contains("send_pg_protocol"));
    assert!(!convergence.contains("PgOutbound"));
}
