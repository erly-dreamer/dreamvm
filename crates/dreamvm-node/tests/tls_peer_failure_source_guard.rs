//! Source contract for physical TLS peer-failure retirement.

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
