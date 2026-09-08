//! Source guard for retirement of the selected raw resident-delivery facade.

fn rust_item<'a>(source: &'a str, marker: &str) -> &'a str {
    let start = source
        .find(marker)
        .unwrap_or_else(|| panic!("missing Rust item: {marker}"));
    let body = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .unwrap_or_else(|| panic!("missing Rust item body: {marker}"));
    let mut depth = 0usize;
    for (offset, byte) in source[body..].bytes().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth = depth
                    .checked_sub(1)
                    .unwrap_or_else(|| panic!("unbalanced Rust item: {marker}"));
                if depth == 0 {
                    return &source[start..=body + offset];
                }
            }
            _ => {}
        }
    }
    panic!("unterminated Rust item: {marker}")
}

fn assert_classic_only(source: &str, marker: &str, cfg: &str) {
    let start = source
        .find(marker)
        .unwrap_or_else(|| panic!("missing classic item: {marker}"));
    let prefix_start = start.saturating_sub(512);
    let prefix = &source[prefix_start..start];
    let cfg_at = prefix
        .rfind(cfg)
        .unwrap_or_else(|| panic!("missing classic cfg for {marker}"));
    assert!(
        prefix[cfg_at..].lines().count() <= 12,
        "classic cfg is not attached to {marker}"
    );
}

#[test]
fn selected_build_excludes_every_raw_resident_delivery_wrapper() {
    let kernel = include_str!("../src/process_kernel.rs");
    let classic = "#[cfg(not(feature = \"term-heap-kernel-migration\"))]";
    let classic_beam =
        "#[cfg(all(feature = \"beam\", not(feature = \"term-heap-kernel-migration\")))]";

    for marker in [
        "pub(crate) fn deliver_off_vm_send(",
        "pub(crate) fn deliver_external_alias(",
        "pub(crate) fn deliver_immediate_pid_down(",
        "pub(crate) fn deliver_immediate_pid_down_reason(",
    ] {
        assert_classic_only(kernel, marker, classic);
    }
    for marker in [
        "pub(crate) fn send_msg_token_prio(",
        "pub(crate) fn deliver_external_user(",
        "pub(crate) fn deliver_external(",
        "pub(crate) fn apply_dist_spawn_request(",
        "pub(crate) fn apply_dist_spawn_reply(",
        "pub(crate) fn cancel_pending_dist_gen_call(",
        "pub(crate) fn resolve_dist_spawn_nodedown(",
        "pub(crate) fn fire_node_monitors(",
    ] {
        assert_classic_only(kernel, marker, classic_beam);
    }

    let helpers = include_str!("../src/run_loop/helpers.rs");
    for marker in [
        "pub(super) fn apply_nodeup_to_subscribers(",
        "pub(super) fn apply_nodedown_subscriber_messages(",
        "pub(super) fn forward_node_event_to_net_kernel(",
    ] {
        assert_classic_only(helpers, marker, classic);
    }
    let beam = include_str!("../src/beam.rs");
    assert_classic_only(beam, "pub fn fire_node_monitors(", classic);
}

#[test]
fn selected_distribution_and_monitor_consumers_use_resident_publication() {
    let drain = include_str!("../src/run_loop/drain.rs");
    let selected_dist = rust_item(drain, "fn apply_selected_dist_event(");
    for forbidden in [
        "deliver_off_vm_send",
        "send_msg_token_prio",
        "deliver_external_alias",
        "deliver_external_user",
        "deliver_external(",
        "apply_dist_spawn_request",
        "apply_dist_spawn_reply",
        "cancel_pending_dist_gen_call",
        "resolve_dist_spawn_nodedown",
        "fire_node_monitors",
    ] {
        assert!(
            !selected_dist.contains(forbidden),
            "selected distribution retained raw wrapper: {forbidden}"
        );
    }
    for required in [
        "publish_selected_dist_message",
        "publish_selected_channel_alias_envelope",
        "publish_selected_dist_exit",
        "publish_selected_dist_monitor",
        "apply_selected_nodeup_event",
        "apply_selected_nodedown_event",
    ] {
        assert!(
            selected_dist.contains(required),
            "selected distribution lost resident authority: {required}"
        );
    }

    let process_monitor = rust_item(drain, "fn apply_process_monitor(");
    assert!(process_monitor.contains("publish_selected_immediate_monitor_down"));
    assert!(process_monitor.contains("MonitorObject::Pid(target.clone())"));
    assert!(process_monitor.contains("Atom::known(\"noproc\")"));

    let host_monitor = rust_item(drain, "fn apply_host_monitor(");
    assert_eq!(
        host_monitor
            .matches("publish_selected_immediate_monitor_down")
            .count(),
        2
    );
    assert!(host_monitor.contains("Atom::known(\"noconnection\")"));
    assert!(host_monitor.contains("MonitorObject::Name"));
    assert!(host_monitor.contains("Atom::known(\"noproc\")"));
}

#[test]
fn immediate_down_prepares_every_owner_before_publication() {
    let kernel = include_str!("../src/process_kernel.rs");
    let publish = rust_item(
        kernel,
        "pub(crate) fn publish_selected_immediate_monitor_down(",
    );
    let without_owned_terms = publish.replace("OwnedTerm::", "");
    for forbidden in ["Term::", "OffHeapTerm", "MsgToken", ".into_term()"] {
        assert!(
            !without_owned_terms.contains(forbidden),
            "immediate DOWN retained raw carrier: {forbidden}"
        );
    }

    let route = publish
        .find("prepare_resident_delivery_route(observer)")
        .expect("exact observer route is prepared");
    let reason = publish
        .find("OwnedTermCohort::reserve_exact_storage(1)")
        .expect("one reason root is reserved");
    let signal = publish
        .find("prepare_signal_recipe_recover(recipe)")
        .expect("the DOWN signal is prepared");
    let origin = publish
        .find("try_reserve_selected_process_monitor_origin")
        .expect("the monitor origin is reserved");
    let origin_commit = publish
        .find("commit_selected_process_monitor_origin")
        .expect("the monitor origin is committed");
    let publication = publish
        .find("commit_prepared_resident_signal_delivery")
        .expect("the prepared DOWN is published");
    assert!(route < reason && reason < signal && signal < origin);
    assert!(origin < origin_commit && origin_commit < publication);
    assert!(publish.contains("SelectedInboundMonitorExitPublication::Retry"));
    assert!(publish.contains("retire_selected_send_values"));
}
