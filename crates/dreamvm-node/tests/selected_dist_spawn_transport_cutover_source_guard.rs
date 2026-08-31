//! Source contract for the selected prepared distribution-spawn transport.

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
fn selected_node_excludes_raw_term_spawn_transport() {
    let node = include_str!("../src/node.rs");
    for method in [
        "pub async fn send_spawn_request(",
        "pub async fn send_spawn_reply(",
    ] {
        let attributes = preceding_attributes(node, method);
        assert!(attributes.contains("#[cfg(not(feature = \"term-heap-kernel-migration\"))]"));
    }

    let connection = include_str!("../../dreamvm-distribution/src/client.rs");
    for method in [
        "fn spawn_options_from_term(options: &Term)",
        "pub async fn send_spawn_request(",
        "pub async fn send_spawn_reply(",
    ] {
        let attributes = preceding_attributes(connection, method);
        assert!(attributes.contains("#[cfg(not(feature = \"term-heap-kernel-migration\"))]"));
    }
    assert!(connection.contains("pub fn prepare_selected_preencoded_spawn_request("));
    assert!(connection.contains("pub fn prepare_selected_preencoded_spawn_reply("));
    assert!(connection.contains("pub fn commit_selected_prepared_spawn_reply<"));

    let legacy_fixture = include_str!("daemon_spawn_reply_monitor.rs");
    assert!(legacy_fixture.starts_with("#![cfg(not(feature = \"term-heap-kernel-migration\"))]"));
}

#[test]
fn selected_driver_installs_canonical_request_and_reply_heads() {
    let driver = include_str!("../src/driver.rs");
    let selected_request = between(
        driver,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\npub(crate) async fn flush_dist_spawn_requests(",
        "/// Deliver `{Tag, Ref, error, noconnection}`",
    );
    assert!(selected_request.contains("install_selected_dist_spawn_requests(node, pending)"));
    assert!(!selected_request.contains(".send_spawn_request("));

    let selected_reply = between(
        driver,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\npub(crate) async fn flush_dist_spawn_replies(",
        "/// Reconcile successful distributed-spawn link replies",
    );
    assert!(selected_reply.contains("install_selected_dist_spawn_replies(node, pending)"));
    assert!(!selected_reply.contains(".send_spawn_reply("));

    let request_head = between(
        driver,
        "impl SelectedDistSpawnHead {",
        "impl SelectedDistSpawnReplyHead {",
    );
    assert!(request_head.contains("node.prepare_selected_dist_spawn_request"));
    assert!(request_head.contains("node.commit_selected_dist_send"));
    assert!(request_head.contains("PreparedFrameAdmissionFailureKind::QueueBusy"));
    assert!(request_head.contains("SelectedDistSpawnStage::Prepared {"));
    let installed_request = between(
        request_head,
        "Failure::Installed(error) =>",
        "SelectedDistSpawnStage::Installed { peer } =>",
    );
    assert!(installed_request.contains("scheduler.dist_inbox_sender()"));
    assert!(installed_request.contains("node.fail_uncertain_connection(&peer, &inbox)"));
    assert!(installed_request.contains("retained.retire()"));
    assert!(installed_request.contains("self.fail_noconnection(scheduler)"));

    let reply_head = between(
        driver,
        "impl SelectedDistSpawnReplyHead {",
        "fn publish_selected_spawn_reply_lost(",
    );
    assert!(reply_head.contains("node.prepare_selected_dist_spawn_reply"));
    assert!(reply_head.contains("node.commit_selected_dist_spawn_reply"));
    assert!(reply_head.contains("PreparedFrameAdmissionFailureKind::QueueBusy"));
    assert!(reply_head.contains("SelectedDistSpawnReplyStage::Prepared {"));
    let installed_reply = between(
        reply_head,
        "Failure::Installed(error) =>",
        "SelectedDistSpawnReplyStage::Installed { peer } =>",
    );
    assert!(installed_reply.contains("scheduler.dist_inbox_sender()"));
    assert!(installed_reply.contains("node.fail_uncertain_connection(&peer, &inbox)"));
    assert!(installed_reply.contains("return SelectedDistSpawnReplyDrive::Complete"));
    assert!(!installed_reply.contains("publish_selected_spawn_reply_lost"));
}

#[test]
fn default_driver_retains_raw_spawn_transport() {
    let driver = include_str!("../src/driver.rs");
    let default_request = between(
        driver,
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\npub(crate) async fn flush_dist_spawn_requests(",
        "/// Retain selected distributed-spawn requests",
    );
    assert!(default_request.contains(".send_spawn_request("));

    let default_reply = between(
        driver,
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\npub(crate) async fn flush_dist_spawn_replies(",
        "#[cfg(feature = \"term-heap-kernel-migration\")]\npub(crate) async fn flush_dist_spawn_replies(",
    );
    assert!(default_reply.contains(".send_spawn_reply("));
}
