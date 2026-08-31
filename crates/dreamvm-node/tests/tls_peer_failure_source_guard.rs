//! Source contract for physical and authenticated-control peer retirement.

fn between<'source>(source: &'source str, start: &str, end: &str) -> &'source str {
    let start = source.find(start).expect("guard start marker");
    let tail = &source[start..];
    let end = tail.find(end).expect("guard end marker");
    &tail[..end]
}

#[test]
fn physical_tls_failures_reach_the_existing_nodedown_terminal() {
    let client = include_str!("../../dreamvm-distribution/src/client.rs");
    let ack = between(
        client,
        "if let Err(err) = self.dispatch_control(DistMessage::UnlinkIdAck",
        "// If collect returned false",
    );
    assert!(ack.contains("DistError::Connection(_) | DistError::Tls(_)"));
    assert!(ack.contains("closed: Some(NodeDownCause::ConnectionClosed)"));
    assert!(ack.contains("other => return Err(other)"));

    let node = include_str!("../src/node.rs");
    let gather = between(
        node,
        "let events = match result {",
        "// Pillar-2 inbound fault injection",
    );
    assert!(gather.contains("Err(DistError::Connection(_) | DistError::Tls(_))"));
    assert!(gather.contains("closed.push((node, NodeDownCause::ConnectionClosed))"));
    assert!(gather.contains("Err(e) => return Err(e.into())"));

    let retirement = between(node, "for (node, cause) in closed {", "Ok(total)");
    assert!(retirement.contains("self.nodedown_fanout(&node, cause, inbox)"));
    assert!(retirement.contains("self.pool.remove(&node)"));
}

#[test]
fn authenticated_control_identity_faults_reach_the_bad_frame_terminal() {
    let node = include_str!("../src/node.rs");
    let routing = between(
        node,
        "if let Some(peer) = self.pool.get_mut(&node) {",
        "total += outcome.routed",
    );
    for fault in [
        "DistError::IdentityClassification(_)",
        "DistError::NonLocalControlIdentity { .. }",
        "DistError::UnexpectedLocalControlIdentity { .. }",
        "DistError::PeerSourceMismatch { .. }",
    ] {
        assert!(routing.contains(fault), "missing peer fault: {fault}");
    }
    assert!(routing.contains("closed.push((node, NodeDownCause::BadFrame))"));
    assert!(routing.contains("continue;"));
    assert!(routing.contains("Err(error) => return Err(error.into())"));

    let retirement = between(node, "for (node, cause) in closed {", "Ok(total)");
    assert!(retirement.contains("self.nodedown_fanout(&node, cause, inbox)"));
    assert!(retirement.contains("self.pool.remove(&node)"));
}
