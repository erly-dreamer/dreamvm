//! Exact source contract for selected node-owned exit fanout.

fn between<'source>(source: &'source str, start: &str, end: &str) -> &'source str {
    let start = source.find(start).expect("guard start marker");
    let tail = &source[start..];
    let end = tail.find(end).expect("guard end marker");
    &tail[..end]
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
        "pub async fn flush_local_link_exit_owned(",
        "pub async fn send_queued_link_noproc(",
    );
    let reason = flush.find("let reason_etf = owned_to_etf(reason)").unwrap();
    let token = flush.find("let token_etf = trace_token").unwrap();
    let peers = flush.find("for peer in self.pool.values_mut()").unwrap();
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
fn selected_reverse_exit_fixture_pins_identical_fanout_and_preframe_failure() {
    let node = include_str!("../src/node.rs");
    let fixture = between(
        node,
        "async fn selected_owned_reverse_exits_convert_before_identical_peer_fanout()",
        "fn process_table(",
    );
    assert_eq!(fixture.matches("attach_selected_test_peer(").count(), 2);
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
