//! Exact source contract for selected node-owned exit fanout.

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
fn selected_node_excludes_every_raw_term_exit_authority() {
    let node = include_str!("../src/node.rs");
    for method in [
        "pub async fn send_spawn_link_exit(",
        "pub async fn send_exit2(",
        "pub async fn send_exit2_alias(",
        "pub(crate) async fn flush_local_link_exit(",
    ] {
        let attributes = preceding_attributes(node, method);
        assert!(attributes.contains("#[cfg(not(feature = \"term-heap-kernel-migration\"))]"));
    }

    let connection = include_str!("../../dreamvm-distribution/src/client.rs");
    for method in [
        "fn select_exit_payload_variants(",
        "pub async fn send_spawn_link_exit(",
        "pub async fn send_exit2(",
        "pub async fn send_exit2_alias(",
    ] {
        let attributes = preceding_attributes(connection, method);
        assert!(attributes.contains("#[cfg(not(feature = \"term-heap-kernel-migration\"))]"));
    }
    for replacement in [
        "pub async fn send_spawn_link_exit_owned(",
        "pub async fn send_exit2_preencoded(",
        "pub async fn send_exit2_alias_preencoded(",
    ] {
        assert!(connection.contains(replacement));
    }

    let client = between(
        connection,
        "pub struct DistClient {",
        "#[cfg(test)]\nmod tests",
    );
    assert!(!client.contains("pub async fn notify_local_exit("));
}

#[test]
fn selected_node_resolves_direct_peers_before_consuming_reasons() {
    let node = include_str!("../src/node.rs");
    let exit2 = between(
        node,
        "pub async fn send_exit2_owned(",
        "pub async fn send_exit2_alias(",
    );
    let alias = between(
        node,
        "pub async fn send_exit2_alias_owned(",
        "pub async fn send_unlink(",
    );
    let exit2_with_token = between(
        node,
        "pub async fn send_exit2_owned_with_token(",
        "pub async fn send_exit2_alias(",
    );
    let alias_with_token = between(
        node,
        "pub async fn send_exit2_alias_owned_with_token(",
        "pub async fn send_unlink(",
    );
    for body in [exit2, alias, exit2_with_token, alias_with_token] {
        assert!(!body.contains("&Term"));
        assert!(!body.contains("OffHeapTerm"));
        assert!(!body.contains(".as_term()"));
    }
    assert!(
        exit2_with_token
            .find("self.pool.get_mut(target_node)")
            .unwrap()
            < exit2_with_token.find("owned_to_etf(reason)").unwrap()
    );
    assert!(
        alias_with_token
            .find("self.pool.get_mut(target_node)")
            .unwrap()
            < alias_with_token.find("admits_selected_alias_exit").unwrap()
    );
    assert!(exit2.contains("send_exit2_owned_with_token"));
    assert!(alias.contains("send_exit2_alias_owned_with_token"));
    assert!(exit2_with_token.contains("owned_seq_trace_to_etf"));
    assert!(alias_with_token.contains("owned_seq_trace_to_etf"));
}

#[test]
fn selected_reverse_exit_converts_every_owner_before_peer_fanout() {
    let node = include_str!("../src/node.rs");
    let flush = between(
        node,
        "pub(crate) async fn flush_local_link_exit_owned(",
        "pub async fn send_queued_link_noproc(",
    );
    let reason = flush.find("let reason_etf = owned_to_etf(reason)").unwrap();
    let token = flush.find("let token_etf = trace_token").unwrap();
    let peers = flush
        .find("for (peer_name, peer) in &mut self.pool")
        .unwrap();
    assert!(reason < token && token < peers);
    assert!(flush.contains("notify_local_exit(pid, &reason_etf, token_etf.as_ref())"));
    assert!(!flush.contains("&Term"));
    assert!(!flush.contains("OffHeapTerm"));

    let driver = include_str!("../src/driver.rs");
    let exits = between(
        driver,
        "pub(crate) async fn flush_dist_exits(",
        "async fn flush_pending_dist_relationship_noprocs",
    );
    let link_exits = between(
        driver,
        "pub(crate) async fn flush_dist_link_exits(",
        "async fn flush_pending_dist_unlinks",
    );
    assert!(exits.contains("send_exit2_owned"));
    assert!(exits.contains("send_exit2_alias_owned"));
    assert!(link_exits.contains("flush_local_link_exit_owned"));
}

#[test]
fn selected_driver_routes_only_owned_exit_carriers() {
    let driver = include_str!("../src/driver.rs");
    let exits = between(
        driver,
        "pub(crate) async fn flush_dist_exits(",
        "async fn flush_pending_dist_relationship_noprocs",
    );
    let default_exits = between(
        exits,
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]",
        "#[cfg(feature = \"term-heap-kernel-migration\")]",
    );
    assert!(default_exits.contains("node.send_exit2("));
    assert!(default_exits.contains("node.send_exit2_alias("));
    let selected_exits = between(
        exits,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n        let result = match to",
        "match result {",
    );
    assert!(selected_exits.contains("node.send_exit2_owned_with_token("));
    assert!(selected_exits.contains("node.send_exit2_alias_owned_with_token("));
    assert!(!selected_exits.contains("node.send_exit2("));
    assert!(!selected_exits.contains("node.send_exit2_alias("));
    assert!(exits.contains("DistError::Connection(_)"));
    assert!(exits.contains("DistError::Tls(_)"));
    assert!(exits.contains("node.fail_uncertain_connection(&target_node, inbox)"));
    assert!(exits.contains("Err(error) => tracing::debug!"));

    let runtime = include_str!("../src/runtime.rs");
    let worker = between(
        runtime,
        "async fn flush_worker_ops(",
        "async fn flush_dynamic_worker_ops(",
    );
    let dynamic = between(
        runtime,
        "async fn flush_dynamic_worker_ops(",
        "#[cfg(all(test, not(feature = \"term-heap-kernel-migration\")))]\nmod tests",
    );
    for drive in [worker, dynamic] {
        let exit = between(
            drive,
            "WorkerDistOp::Exits(batch)",
            "WorkerDistOp::SpawnRequests",
        );
        assert!(exit.contains("scheduler.dist_inbox_sender()"));
        assert!(exit.contains("flush_dist_exits(&mut self.node, batch, &inbox)"));
    }

    let reverse = between(
        driver,
        "pub(crate) async fn flush_dist_link_exits(",
        "async fn flush_pending_dist_unlinks",
    );
    let default_reverse = between(
        reverse,
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]",
        "#[cfg(feature = \"term-heap-kernel-migration\")]",
    );
    assert!(default_reverse.contains(".flush_local_link_exit("));
    let selected_reverse = between(
        reverse,
        "#[cfg(feature = \"term-heap-kernel-migration\")]",
        "match result",
    );
    assert!(selected_reverse.contains(".flush_local_link_exit_owned("));
    assert!(!selected_reverse.contains(".flush_local_link_exit("));

    let spawn_link = between(
        driver,
        "async fn flush_dist_spawn_link(",
        "#[cfg(all(test, feature = \"term-heap-kernel-migration\"))]\nmod selected_tests",
    );
    let default_spawn_link = between(
        spawn_link,
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]",
        "#[cfg(feature = \"term-heap-kernel-migration\")]",
    );
    assert!(default_spawn_link.contains(".send_spawn_link_exit("));
    let selected_spawn_link = between(
        spawn_link,
        "#[cfg(feature = \"term-heap-kernel-migration\")]",
        "DetachedDistSpawnLinkOutcome::Bind",
    );
    assert!(selected_spawn_link.contains(".send_spawn_link_exit_owned("));
    assert!(!selected_spawn_link.contains(".send_spawn_link_exit("));
    assert!(selected_spawn_link.contains("DistError::Connection(_)"));
    assert!(selected_spawn_link.contains("DistError::Tls(_)"));
    assert!(selected_spawn_link.contains("node.fail_uncertain_connection("));
    assert!(selected_spawn_link.contains("scheduler.dist_inbox_sender()"));
    assert!(selected_spawn_link.contains("Ok(_) => {}"));

    let bind = &spawn_link[spawn_link
        .find("DetachedDistSpawnLinkOutcome::Bind")
        .expect("bind branch")..];
    assert!(
        bind.find("node.bind_spawn_reply_link(").unwrap()
            < bind.find("deliver_noconnection_link_exit(").unwrap()
    );

    let node = include_str!("../src/node.rs");
    let failure = between(
        node,
        "pub(crate) fn fail_uncertain_connection(",
        "/// Bind a reserved inbound registered-name monitor",
    );
    assert!(
        failure.find("self.nodedown_fanout(").unwrap()
            < failure.find("self.pool.remove(peer_node)").unwrap()
    );
}

#[test]
fn reverse_exit_capacity_retry_and_failed_peer_retirement_are_source_exact() {
    let process = include_str!("../../dreamvm-process/src/table.rs");
    let drain = between(
        process,
        "pub struct PendingDistLinkExitDrain",
        "impl std::iter::FusedIterator for PendingDistLinkExitDrain",
    );
    assert!(drain.contains("entries: OwnedBatchDrain<PendingDistLinkExit>"));
    assert!(drain.contains("pub fn restore_front("));
    let state = between(
        process,
        "pub fn take_pending_dist_link_exits(",
        "pub fn take_pending_dist_relationship_noprocs(",
    );
    assert!(state.contains("PendingDistLinkExitDrain::from_owned"));
    assert!(state.contains("restore_pending_dist_link_exits"));
    assert!(state.contains("self.pending_dist_link_exits.restore_front"));

    let outbox = include_str!("../../dreamvm-sched/src/dist_outbox.rs");
    let outbox = between(
        outbox,
        "pub fn take_link_exits(",
        "pub fn take_relationship_noprocs(",
    );
    assert!(outbox.contains("PendingDistLinkExitDrain"));
    assert!(outbox.contains("restore_link_exits"));

    let node = include_str!("../src/node.rs");
    let admission = between(
        node,
        "pub(crate) fn prepare_reverse_exit_fanout(",
        "pub(crate) async fn flush_local_link_exit(",
    );
    assert!(admission.contains(".try_reserve_exact(self.pool.len())"));
    let selected = between(
        node,
        "pub(crate) async fn flush_local_link_exit_owned(",
        "pub async fn send_queued_link_noproc(",
    );
    assert!(selected.contains("for (peer_name, peer) in &mut self.pool"));
    assert!(selected.contains("failures.push(ReverseExitPeerFailure"));

    let driver = include_str!("../src/driver.rs");
    let drive = between(
        driver,
        "pub(crate) async fn flush_dist_link_exits(",
        "async fn flush_pending_dist_unlinks",
    );
    assert!(
        drive.find("node.prepare_reverse_exit_fanout()").unwrap()
            < drive.find("let PendingDistLinkExit").unwrap()
    );
    assert!(drive.contains("pending.restore_front(entry)"));
    assert!(drive.contains("node.fail_uncertain_connection(&failure.peer, inbox)"));

    let runtime = include_str!("../src/runtime.rs");
    assert!(runtime.contains("pending_link_exits: Option<PendingDistLinkExitDrain>"));
    let worker = between(
        runtime,
        "async fn flush_worker_ops(",
        "async fn flush_dynamic_worker_ops(",
    );
    assert!(
        worker.find("if limit == 0").unwrap()
            < worker.find("self.pending_link_exits.take()").unwrap()
    );
    assert!(
        worker.find("self.pending_link_exits.take()").unwrap()
            < worker.find("self.worker_ops_rx.try_recv()").unwrap()
    );
}

#[test]
fn selected_reverse_exit_fixture_pins_identical_fanout_and_preframe_failure() {
    let node = include_str!("../src/node.rs");
    let fixture = between(
        node,
        "async fn selected_owned_reverse_exits_convert_before_identical_peer_fanout()",
        "async fn selected_reverse_exit_attempts_healthy_peer_then_retires_saturated_peer()",
    );
    assert_eq!(fixture.matches("attach_test_peer(").count(), 2);
    assert_eq!(fixture.matches("next_selected_test_message(").count(), 4);
    assert!(fixture.contains("OwnedSeqTraceToken::fixture("));
    assert!(fixture.contains("EtfTerm::SmallInteger(1)"));
    assert!(fixture.contains("EtfTerm::SmallInteger(19)"));
    assert!(fixture.contains("EtfTerm::SmallInteger(17)"));
    assert!(fixture.contains("i64::MAX"));
    assert_eq!(
        fixture.matches("assert_no_selected_test_message(").count(),
        2
    );
    assert_eq!(fixture.matches(".dist_links").count(), 2);

    let manifest = include_str!("../Cargo.toml");
    assert!(manifest.contains("test-observability = [\"dreamvm-process/test-observability\"]"));
}
