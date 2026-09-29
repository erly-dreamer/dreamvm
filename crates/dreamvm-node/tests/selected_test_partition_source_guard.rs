//! Source contract for selected node test partitioning.

fn preceding_attributes<'source>(source: &'source str, item: &str) -> &'source str {
    let item = source.find(item).expect("guard item marker");
    let prefix = &source[..item];
    let start = prefix.rfind("\n\n").map_or(0, |offset| offset + 2);
    &source[start..item]
}

#[test]
fn legacy_unit_modules_are_gated_without_hiding_selected_counterparts() {
    let embed = include_str!("../src/embed.rs");
    assert!(
        preceding_attributes(embed, "mod multi_scheduler_tests {")
            .contains("#[cfg(all(test, not(feature = \"term-heap-kernel-migration\")))]")
    );

    let runtime = include_str!("../src/runtime.rs");
    assert!(
        preceding_attributes(runtime, "mod tests {")
            .contains("#[cfg(all(test, not(feature = \"term-heap-kernel-migration\")))]")
    );

    let driver = include_str!("../src/driver.rs");
    assert!(
        preceding_attributes(driver, "mod selected_tests {")
            .contains("#[cfg(all(test, feature = \"term-heap-kernel-migration\"))]")
    );
    assert!(
        preceding_attributes(driver, "mod tests {")
            .contains("#[cfg(all(test, not(feature = \"term-heap-kernel-migration\")))]")
    );
    for selected_test in [
        "selected_failed_remote_link_queues_one_noconnection_exit",
        "selected_spawn_link_bind_after_disconnect_queues_one_exit",
    ] {
        assert!(driver.contains(selected_test));
    }

    let node = include_str!("../src/node.rs");
    assert!(preceding_attributes(node, "mod tests {").contains("#[cfg(test)]"));
    assert!(
        preceding_attributes(node, "mod default_only {")
            .contains("#[cfg(not(feature = \"term-heap-kernel-migration\"))]")
    );
    for selected_test in [
        "selected_owned_exits_drop_cleanly_without_a_live_peer",
        "selected_owned_reverse_exits_convert_before_identical_peer_fanout",
        "selected_reverse_exit_attempts_healthy_peer_then_retires_saturated_peer",
        "direct_alias_exit_transport_failure_retires_peer_relationships",
    ] {
        let position = node.find(selected_test).expect("selected node test");
        let default_only = node
            .find("mod default_only {")
            .expect("default-only module");
        assert!(
            position < default_only,
            "{selected_test} remains selected-active"
        );
    }
}

#[test]
fn selected_public_integration_replacements_are_not_file_gated() {
    let pg = include_str!("pg_cross_node_convergence.rs");
    let call = include_str!("remote_node_call.rs");
    assert!(!pg.starts_with("#![cfg(not(feature = \"term-heap-kernel-migration\"))]"));
    assert!(!call.starts_with("#![cfg(not(feature = \"term-heap-kernel-migration\"))]"));
    assert!(pg.contains("SchedulerCommand::DriveNode"));
    assert!(pg.contains("drive_scheduler_boot_once"));
    assert!(!pg.contains("PendingDistSendBatch"));
    assert!(!pg.contains("flush_dist_send_batch"));
    assert!(call.contains("selected_public_node_call_crosses_a_live_two_vm_link"));

    let busy_drain = include_str!("daemon_busy_dist_drain.rs");
    assert!(!busy_drain.starts_with("#![cfg(not(feature = \"term-heap-kernel-migration\"))]"));
    let busy_live_suspend = include_str!("daemon_busy_dist_live_suspend.rs");
    assert!(
        !busy_live_suspend.starts_with("#![cfg(not(feature = \"term-heap-kernel-migration\"))]")
    );
}
