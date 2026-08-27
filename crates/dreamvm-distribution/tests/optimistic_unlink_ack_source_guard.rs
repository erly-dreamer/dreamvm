//! Exact source contract for connection-owned unlink acknowledgements.

fn between<'source>(source: &'source str, start: &str, end: &str) -> &'source str {
    let start = source.find(start).expect("guard start marker");
    let tail = &source[start..];
    let end = tail.find(end).expect("guard end marker");
    &tail[..end]
}

#[test]
fn scheduler_inbox_route_owns_one_complete_unlink_acknowledgement() {
    let client = include_str!("../src/client.rs");
    let route = between(
        client,
        "pub async fn route_events_to_inbox(",
        "pub fn record_local_monitor(",
    );

    let retire = route
        .find("self.dist_links.remove(&key, from)")
        .expect("exact connection pair retirement");
    let collect = route
        .find("collect_dist_events_for_recipient(")
        .expect("scheduler event collection");
    let acknowledge = route
        .find("self.dispatch_control(DistMessage::UnlinkIdAck")
        .expect("connection-owned unlink acknowledgement");

    assert!(retire < collect && collect < acknowledge);
    assert_eq!(
        route.matches("DistMessage::UnlinkIdAck").count(),
        1,
        "the connection route must own one acknowledgement emitter",
    );
    assert!(route.contains("id: *id"));
    assert!(route.contains("from: to.clone()"));
    assert!(route.contains("to: from.clone()"));
    assert!(!route.contains("PendingDistUnlinkAck"));
}
