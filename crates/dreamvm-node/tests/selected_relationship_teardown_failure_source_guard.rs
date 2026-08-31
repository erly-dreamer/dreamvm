//! Source contract for selected distribution relationship teardown failure.

fn between<'source>(source: &'source str, start: &str, end: &str) -> &'source str {
    let start = source.find(start).expect("guard start marker");
    let tail = &source[start..];
    let end = tail.find(end).expect("guard end marker");
    &tail[..end]
}

#[test]
fn demonitor_and_unlink_transport_errors_retire_the_exact_peer() {
    let driver = include_str!("../src/driver.rs");
    let demonitor = between(
        driver,
        "pub(crate) async fn flush_dist_demonitors(",
        "/// Drain `pending_dist_links`",
    );
    assert!(demonitor.contains("inbox: &DistInboxSender"));
    assert!(demonitor.contains("Err(e) =>"));
    assert!(demonitor.contains("node.fail_uncertain_connection(peer_node, inbox)"));

    let unlink = between(
        driver,
        "pub(crate) async fn flush_dist_unlinks(",
        "/// Drain `pending_dist_replies`",
    );
    assert!(unlink.contains("inbox: &DistInboxSender"));
    assert!(unlink.contains("Err(e) =>"));
    assert!(unlink.contains("node.fail_uncertain_connection(&entry.target_node, inbox)"));
}

#[test]
fn primary_and_worker_drains_supply_the_scheduler_inbox() {
    let driver = include_str!("../src/driver.rs");
    let primary_demonitor = between(
        driver,
        "async fn flush_pending_dist_demonitors(",
        "/// Send monitor teardown",
    );
    assert!(primary_demonitor.contains("let inbox = scheduler.dist_inbox_sender()"));
    assert!(primary_demonitor.contains("flush_dist_demonitors(node, pending, &inbox)"));
    let primary_unlink = between(
        driver,
        "async fn flush_pending_dist_unlinks(",
        "/// Send unlink handshakes",
    );
    assert!(primary_unlink.contains("let inbox = scheduler.dist_inbox_sender()"));
    assert!(primary_unlink.contains("flush_dist_unlinks(node, pending, &inbox)"));

    let runtime = include_str!("../src/runtime.rs");
    assert_eq!(
        runtime
            .matches("flush_dist_demonitors(&mut self.node, batch, &inbox)")
            .count(),
        2
    );
    assert_eq!(
        runtime
            .matches("flush_dist_unlinks(&mut self.node, batch, &inbox)")
            .count(),
        2
    );
}

#[test]
fn successful_lower_controls_mutate_tables_only_after_admission() {
    let client = include_str!("../../dreamvm-distribution/src/client.rs");
    let demonitor = between(
        client,
        "pub async fn send_demonitor_p_target(",
        "/// Send an already wire-resolved",
    );
    assert!(
        demonitor.find("self.dispatch_control(").unwrap()
            < demonitor.find("self.local_monitors.remove(ref_)").unwrap()
    );

    let unlink = between(
        client,
        "pub async fn send_unlink(",
        "/// Reply `noproc` to one inbound link",
    );
    assert!(
        unlink.find("self.dispatch_control(").unwrap()
            < unlink.find("self.dist_links.remove(").unwrap()
    );
}

#[test]
fn connection_failure_snapshots_relationships_before_pool_removal() {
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

    let fanout = between(
        node,
        "fn emit_nodedown_event(",
        "/// Record `node` as dropped",
    );
    assert!(fanout.contains("peer.conn.dist_links.links_on_nodedown()"));
    assert!(fanout.contains("peer.conn.local_monitors.entries_on_nodedown()"));
}
