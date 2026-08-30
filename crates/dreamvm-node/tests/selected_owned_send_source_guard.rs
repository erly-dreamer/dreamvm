//! Source contract for the selected bounded distribution-send encoder.

fn between<'source>(source: &'source str, start: &str, end: &str) -> &'source str {
    let start = source.find(start).expect("guard start marker");
    let tail = &source[start..];
    let end = tail.find(end).expect("guard end marker");
    &tail[..end]
}

#[test]
fn selected_send_uses_one_source_retaining_bounded_etf_session() {
    let driver = include_str!("../src/driver.rs");
    let encode = between(
        driver,
        "async fn encode_selected_dist_source(",
        "fn selected_dist_scalar(",
    );
    assert!(encode.contains("SelectedOwnedEtfEncodeSession::new(source)"));
    assert!(encode.contains("SELECTED_DIST_ETF_WORK_BUDGET"));
    assert!(encode.contains("SelectedOwnedEtfEncodeProgress::Pending"));
    assert!(encode.contains("SelectedOwnedEtfEncodeProgress::NeedCapacity"));
    assert!(encode.contains("pending.reserve_work_capacity(required)"));
    assert!(encode.contains("source: pending.into_source()"));
    assert!(encode.contains("SelectedOwnedEtfEncodeProgress::Ready"));
    assert!(encode.contains("tokio::task::yield_now().await"));
    assert!(!encode.contains("Term::"));
    assert!(!encode.contains("OffHeapTerm"));
    assert!(!encode.contains("owned_to_etf"));
}

#[test]
fn selected_distribution_fifo_finishes_message_and_token_before_wire_publication() {
    let driver = include_str!("../src/driver.rs");
    let flush = between(
        driver,
        "pub(crate) async fn flush_dist_sends(\n    node: &mut DreamNode,\n    pending: Vec<DetachedOwnedDistSend>",
        "#[cfg(all(test, not(feature = \"term-heap-kernel-migration\")))]",
    );
    let message = flush
        .find("encode_selected_dist_source(message).await")
        .unwrap();
    let token = flush
        .find("encode_selected_dist_token(&from, token).await")
        .unwrap();
    let pid_publish = flush.find("send_preencoded_owned").unwrap();
    let alias_publish = flush.find("send_preencoded_alias_owned").unwrap();
    assert!(message < token);
    assert!(token < pid_publish);
    assert!(token < alias_publish);
    assert!(flush.contains("for send in pending"));
    assert!(!flush.contains("join_all"));
    assert!(!flush.contains("send_owned("));
    assert!(!flush.contains("send_alias_owned("));
    assert!(!flush.contains("owned_to_etf"));
}

#[test]
fn selected_node_transport_accepts_only_complete_preencoded_values() {
    let node = include_str!("../src/node.rs");
    let pid = between(
        node,
        "pub async fn send_preencoded_owned(",
        "// -----------------------------------------------------------------------\n    // Broadcast fan-out",
    );
    let alias = between(
        node,
        "pub async fn send_preencoded_alias_owned(",
        "// -----------------------------------------------------------------------\n    // Incoming signal routing",
    );
    for body in [pid, alias] {
        assert!(body.contains("message: EtfTerm"));
        assert!(body.contains("trace_token: Option<EtfTerm>"));
        assert!(!body.contains("OwnedTerm"));
        assert!(!body.contains("OffHeapTerm"));
        assert!(!body.contains("owned_to_etf"));
    }
}
