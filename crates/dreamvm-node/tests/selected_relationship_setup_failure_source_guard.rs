//! Source contract for selected distribution relationship setup failure.

fn between<'source>(source: &'source str, start: &str, end: &str) -> &'source str {
    let start = source.find(start).expect("guard start marker");
    let tail = &source[start..];
    let end = tail.find(end).expect("guard end marker");
    &tail[..end]
}

#[test]
fn setup_drains_distinguish_missing_peers_from_uncertain_transports() {
    let driver = include_str!("../src/driver.rs");
    let monitor = between(
        driver,
        "pub(crate) async fn flush_dist_monitors(",
        "/// Bind inbound registered-name monitors",
    );
    assert!(monitor.contains("Ok(true) => true"));
    assert!(monitor.contains("Ok(false) => false"));
    assert!(monitor.contains("Err(error) =>"));
    assert!(monitor.contains("matches!(&error, NodeCoordError::Transport(_))"));
    assert!(monitor.contains("node.fail_uncertain_connection(peer_node, &inbox)"));
    assert!(monitor.contains("publish_selected_noconnection_monitor_exit("));

    let link = between(
        driver,
        "pub(crate) async fn flush_dist_links(",
        "/// Queue the local half",
    );
    assert!(link.contains("Ok(true) => true"));
    assert!(link.contains("Ok(false) => false"));
    assert!(link.contains("Err(error) =>"));
    assert!(link.contains("node.fail_uncertain_connection(&entry.target_node, &inbox)"));
    assert!(link.contains("deliver_noconnection_link_exit("));
}

#[test]
fn lower_setup_is_direct_and_publishes_tables_only_after_admission() {
    let client = include_str!("../../dreamvm-distribution/src/client.rs");
    let monitor = between(
        client,
        "async fn send_monitor_p_for(",
        "/// Bind an inbound registered-name monitor",
    );
    let monitor_admission = monitor.find("self.dispatch_control(").unwrap();
    assert!(monitor_admission < monitor.find("self.local_monitors").unwrap());
    assert!(!monitor.contains("dispatch_with_backpressure"));

    let link = between(
        client,
        "pub async fn send_link(",
        "/// Record a link confirmed",
    );
    let link_admission = link.find("self.dispatch_control(").unwrap();
    assert!(link_admission < link.find("self.dist_links.insert(").unwrap());
    assert!(!link.contains("dispatch_with_backpressure"));
}

#[test]
fn transport_retirement_snapshots_before_removing_the_peer() {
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
