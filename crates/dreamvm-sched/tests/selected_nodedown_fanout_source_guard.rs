//! Source guard for the selected node-down relationship and observer fanout.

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

#[test]
fn nodedown_front_retains_every_nonspawn_cursor() {
    let io = include_str!("../src/io.rs");
    let pending = rust_item(io, "pub(crate) struct PendingSelectedNodeDownFanout");
    for required in [
        "next_connection_link: usize",
        "next_connection_monitor: usize",
        "connection_links: std::sync::Arc<[(DreamPid, DreamPid)]>",
        "backstop_links: Vec<(DreamPid, DreamPid)>",
        "pending_spawn_monitors: Vec<dreamvm_process::PendingDistSpawnMonitor>",
        "pending_spawn_replies: Vec<SelectedNodeDownSpawnReply>",
        "noconnection_result: dreamvm_process::DistSpawnReplyResult",
        "spawn_cleanups: Vec<Option<dreamvm_process::DistSpawnCleanupState>>",
        "pending_monitors: Vec<dreamvm_process::PendingDistMonitor>",
        "pending_channel_monitors: Vec<dreamvm_term::Ref>",
        "inbound_name_monitors: Vec<(dreamvm_term::Ref, DreamPid)>",
        "next_route: usize",
        "subscribers: Vec<SelectedNodeUpSubscriber>",
        "node_monitors: Vec<SelectedNodeMonitorDown>",
        "net_kernel: Option<DreamPid>",
        "incident: Option<crate::host_attachment::HostPanic>",
    ] {
        assert!(
            pending.contains(required),
            "missing retained role: {required}"
        );
    }
    for forbidden in ["Term", "OffHeapTerm", "ExecutionWord", "OwnedTerm"] {
        assert!(
            !pending.contains(forbidden),
            "runtime term authority escaped into the cursor: {forbidden}"
        );
    }

    let scheduler_io = rust_item(io, "pub struct SchedulerIo");
    assert!(scheduler_io.contains("pending_selected_nodedown"));
    let constructor = rust_item(io, "pub fn new(");
    assert!(constructor.contains("pending_selected_nodedown: None"));
}

#[test]
fn nodedown_snapshot_is_allocation_complete_before_effect() {
    let drain = include_str!("../src/run_loop/drain.rs");
    let prepare = rust_item(drain, "fn prepare_selected_nodedown_fanout(");
    for required in [
        "visit_residents",
        "try_reserve_exact(backstop_count)",
        "try_reserve_exact(subscriber_count)",
        "try_reserve_exact(node_monitor_count)",
        "pending_dist_spawn_monitors",
        "pending_dist_monitors",
        "pending_off_vm_remote_channel_monitors",
        "snapshot_selected_inbound_name_monitors_for_peer",
        "dist_spawn_reply_state",
        "take_selected_dist_spawn_cleanups_for_node",
        "try_reserve_exact(\"noconnection\".len())",
        "next_route = usize::from(route_end != 0)",
        "services.whereis_name(&name)",
    ] {
        assert!(
            prepare.contains(required),
            "missing snapshot law: {required}"
        );
    }
    assert_eq!(prepare.matches("visit_residents").count(), 2);

    let apply = rust_item(drain, "fn apply_selected_nodedown_event(");
    let take = apply
        .find("pending_selected_nodedown.take()")
        .expect("the durable cursor is withdrawn once");
    let prepare_at = apply
        .find("prepare_selected_nodedown_fanout")
        .expect("the complete fanout is prepared");
    let reply = apply
        .find("take_selected_pending_dist_spawn_request")
        .expect("the dead peer's queued source is withdrawn once");
    let cleanup = apply
        .find("pending.next_spawn_cleanup")
        .expect("the claimed shared cleanup advances one source at a time");
    assert!(take < prepare_at && prepare_at < reply && reply < cleanup);
    assert!(
        apply
            .matches("pending_selected_nodedown = Some(pending)")
            .count()
            >= 14
    );
    assert!(apply.matches("return Err(event)").count() >= 14);
    assert!(apply.contains("publish_selected_dist_spawn_reply"));
    assert!(apply.contains("SelectedDistSpawnReplyPublication::Retry"));
}

#[test]
fn nodedown_orders_each_effect_before_its_cursor_advance() {
    let drain = include_str!("../src/run_loop/drain.rs");
    let apply = rust_item(drain, "fn apply_selected_nodedown_event(");
    for (effect, advance) in [
        (
            "publish_selected_dist_spawn_reply",
            "pending.next_pending_spawn_reply += 1",
        ),
        (
            "apply_selected_dist_event(relationship)",
            "pending.next_connection_link += 1",
        ),
        (
            "publish_selected_nodedown_pending_monitor",
            "pending.next_pending_monitor += 1",
        ),
        (
            "publish_selected_dist_name_demonitor",
            "pending.next_inbound_name_monitor += 1",
        ),
        (
            "destination.push(DistEvent::NodeDownShard",
            "pending.next_route += 1",
        ),
        (
            "publish_selected_message_build_plan(&subscriber.pid",
            "pending.next_subscriber += 1",
        ),
        (
            "commit_selected_node_monitor_down",
            "pending.next_node_monitor += 1",
        ),
    ] {
        let effect_at = apply
            .find(effect)
            .unwrap_or_else(|| panic!("missing effect: {effect}"));
        let advance_at = apply[effect_at..]
            .find(advance)
            .map(|offset| effect_at + offset)
            .unwrap_or_else(|| panic!("missing advance after {effect}: {advance}"));
        assert!(effect_at < advance_at);
    }

    let selected = rust_item(drain, "fn apply_selected_dist_event(");
    assert!(selected.contains("DistEvent::NodeDown { .. }"));
    assert!(selected.contains("DistEvent::NodeDownShard { .. }"));
    assert!(!selected.contains("apply_nodedown_to_kernel"));
}

#[test]
fn nodedown_uses_rootless_reason_and_real_two_node_evidence() {
    let resources = include_str!("../../dreamvm-resources/src/cross_sched.rs");
    let reason = rust_item(resources, "pub enum SelectedEtfExitReason");
    assert!(reason.contains("Noconnection"));
    assert!(!reason.contains("Noconnection("));

    let kernel = include_str!("../src/process_kernel.rs");
    let monitor = rust_item(
        kernel,
        "pub(crate) fn publish_selected_nodedown_pending_monitor(",
    );
    assert!(monitor.contains("DistMonitorTarget::Pid"));
    assert!(monitor.contains("DistMonitorTarget::Name"));
    assert!(!monitor.contains("to_owned"));
    assert!(!monitor.contains("Term::"));

    let integration = include_str!("../../dreamvm-node/tests/nodedown_fanout.rs");
    for required in [
        "Peer-disconnect (nodedown) fan-out integration test",
        "linker must receive a nodedown exit signal",
        "watcher must receive a nodedown DOWN signal",
        "monitor_nodes subscriber must receive",
    ] {
        assert!(
            integration.contains(required),
            "missing two-node evidence: {required}"
        );
    }
}

#[test]
fn nodedown_claims_owned_spawn_sources_only_after_cursor_admission() {
    let table = include_str!("../../dreamvm-process/src/table.rs");
    let cleanups = rust_item(table, "pub fn take_selected_dist_spawn_cleanups_for_node(");
    let reserve_keys = cleanups
        .find("keys.try_reserve_exact(count)")
        .expect("cleanup keys reserve before claim");
    let reserve_sources = cleanups
        .find("cleanups.try_reserve_exact(count)")
        .expect("cleanup source slots reserve before claim");
    let remove = cleanups
        .find(".entries\n                    .remove(&key)")
        .expect("cleanup sources leave the registry once");
    assert!(reserve_keys < reserve_sources && reserve_sources < remove);

    let request = rust_item(table, "pub fn take_selected_pending_dist_spawn_request(");
    let find = request
        .find(".position(|request|")
        .expect("the exact requester/ref position is found first");
    let remove = request
        .find("pending_dist_spawn_requests.remove(position)")
        .expect("the exact request source is withdrawn once");
    assert!(find < remove);
}
