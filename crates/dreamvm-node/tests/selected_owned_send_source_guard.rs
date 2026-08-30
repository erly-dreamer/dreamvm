//! Source contract for the selected bounded distribution-send encoder.

fn between<'source>(source: &'source str, start: &str, end: &str) -> &'source str {
    let start = source.find(start).expect("guard start marker");
    let tail = &source[start..];
    let end = tail.find(end).expect("guard end marker");
    &tail[..end]
}

#[test]
fn selected_send_retains_one_bounded_fifo_head_across_drive_calls() {
    let driver = include_str!("../src/driver.rs");
    let head = between(
        driver,
        "enum SelectedDistSendStage {",
        "/// One scheduler's outbound distribution sends",
    );
    for state in [
        "Initial {",
        "EncodingMessage {",
        "EncodingTokenLabel {",
        "Encoded {",
        "FrameSource {",
        "Prepared {",
    ] {
        assert!(head.contains(state), "missing durable state {state}");
    }
    assert!(head.contains("SelectedOwnedEtfEncodeSession::new_with_wire_limit"));
    assert!(head.contains("session.resume(SELECTED_DIST_ETF_WORK_BUDGET)"));
    assert!(head.contains("SelectedOwnedEtfEncodeProgress::NeedCapacity"));
    assert!(head.contains("session.reserve_work_capacity(required)"));
    assert!(head.contains("SelectedOwnedEtfEncodeProgress::Ready"));
    assert!(head.contains("PreencodedEtfTerm::try_from_chunks"));
    assert!(head.contains("PreencodedEtfTerm::try_from_wrapped_chunks"));
    assert!(head.contains("node.prepare_selected_dist_send"));
    assert!(head.contains("node.commit_selected_dist_send"));
    assert!(!head.contains("tokio::task::yield_now"));
    assert!(!head.contains("block_on"));
    assert!(!head.contains("erly_etf::Term"));
    assert!(!head.contains("OffHeapTerm"));
    assert!(!head.contains("owned_to_etf"));
}

#[test]
fn selected_fifo_publishes_one_irreversible_hook_per_admission() {
    let driver = include_str!("../src/driver.rs");
    let publication = between(
        driver,
        "fn publish_one_magic_reference(",
        "fn retire_selected_owned(",
    );
    assert!(publication.contains("message_saves"));
    assert!(publication.contains("token_saves.next()"));
    assert!(publication.contains("save.publish()"));
    assert!(publication.contains("SelectedDistPublicationFailure::More"));
    assert!(publication.contains("catch_unwind"));
}

#[test]
fn selected_ingress_never_loops_a_batch_to_completion() {
    let driver = include_str!("../src/driver.rs");
    let flush = between(
        driver,
        "pub(crate) async fn flush_dist_sends(\n    node: &mut DreamNode,\n    pending: Vec<DetachedOwnedDistSend>",
        "#[cfg(all(test, not(feature = \"term-heap-kernel-migration\")))]",
    );
    assert!(flush.contains("selected_dist_send_ingress = Some(pending.into_iter())"));
    assert!(!flush.contains("for send in pending"));
    assert!(!flush.contains("while"));
    assert!(!flush.contains("block_on"));
    assert!(!flush.contains("send_preencoded_owned"));
}
