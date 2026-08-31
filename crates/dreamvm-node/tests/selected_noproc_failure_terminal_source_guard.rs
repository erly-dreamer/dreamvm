//! Source contract for uncertain selected noproc control-reply failure.

fn between<'source>(source: &'source str, start: &str, end: &str) -> &'source str {
    let start = source.find(start).expect("guard start marker");
    let tail = &source[start..];
    let end = tail.find(end).expect("guard end marker");
    &tail[..end]
}

#[test]
fn drained_noproc_replies_have_one_connection_failure_terminal() {
    let driver = include_str!("../src/driver.rs");
    let relationships = between(
        driver,
        "pub(crate) async fn flush_dist_relationship_noprocs(",
        "/// Drain `pending_dist_link_exits`",
    );
    assert!(relationships.contains("inbox: &DistInboxSender"));
    assert!(relationships.contains("node.fail_uncertain_connection(peer_node, inbox)"));
    assert!(relationships.contains("if let Err(error) = result"));

    let monitors = between(
        driver,
        "pub(crate) async fn flush_dist_noproc_replies(",
        "/// Drain `pending_dist_spawn_requests`",
    );
    assert!(monitors.contains("inbox: &DistInboxSender"));
    assert!(monitors.contains("Ok(false) =>"));
    assert!(monitors.contains("node.fail_uncertain_connection(&reply.peer_node, inbox)"));
}

#[test]
fn worker_and_primary_drains_supply_the_exact_scheduler_inbox() {
    let driver = include_str!("../src/driver.rs");
    let primary = between(
        driver,
        "async fn flush_pending_dist_relationship_noprocs(",
        "/// Resolve relationship setup races",
    );
    assert!(primary.contains("let inbox = scheduler.dist_inbox_sender()"));
    assert!(primary.contains("flush_dist_relationship_noprocs(node, pending, &inbox)"));

    let runtime = include_str!("../src/runtime.rs");
    assert_eq!(
        runtime
            .matches("flush_dist_relationship_noprocs(&mut self.node, batch, &inbox)")
            .count(),
        2
    );
    assert_eq!(
        runtime
            .matches("flush_dist_noproc_replies(&mut self.node, batch, &inbox)")
            .count(),
        2
    );
}

#[test]
fn connection_failure_publishes_nodedown_before_peer_removal() {
    let node = include_str!("../src/node.rs");
    let failure = between(
        node,
        "pub(crate) fn fail_uncertain_connection(",
        "/// Bind a reserved inbound registered-name monitor",
    );
    let fanout = failure.find("self.nodedown_fanout(").unwrap();
    let removal = failure.find("self.pool.remove(peer_node)").unwrap();
    assert!(fanout < removal);
    assert!(failure.contains("NodeDownCause::ConnectionClosed"));
}

#[test]
fn lower_control_reply_retires_connection_tables_before_enqueue() {
    let client = include_str!("../../dreamvm-distribution/src/client.rs");
    let link = between(
        client,
        "pub async fn send_queued_link_noproc(",
        "/// Reply `noproc` to one inbound monitor",
    );
    assert!(
        link.find(".take_exit(").unwrap() < link.find("self.dispatch_control(message)").unwrap()
    );

    let monitor = between(
        client,
        "pub async fn send_queued_monitor_noproc(",
        "/// Reply to an inbound `DOP_MONITOR_P`",
    );
    assert!(
        monitor.find(".take_down(").unwrap()
            < monitor.find("self.dispatch_control(message)").unwrap()
    );
}
