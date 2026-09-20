//! Source guard for the selected node-up fan-out transaction.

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
fn nodeup_front_retains_the_complete_fanout_cursor() {
    let io = include_str!("../src/io.rs");
    let pending = rust_item(io, "pub(crate) struct PendingSelectedNodeUpFanout");
    for required in [
        "node: erly_symbols::NodeName",
        "connection_id: Option<u64>",
        "is_hidden: bool",
        "next_route: usize",
        "route_end: usize",
        "subscribers: Vec<SelectedNodeUpSubscriber>",
        "next_subscriber: usize",
        "net_kernel: Option<DreamPid>",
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
    assert!(scheduler_io.contains("pending_selected_nodeup"));
    let constructor = rust_item(io, "pub fn new(");
    assert!(constructor.contains("pending_selected_nodeup: None"));
}

#[test]
fn nodeup_snapshot_precedes_every_visible_effect() {
    let drain = include_str!("../src/run_loop/drain.rs");
    let prepare = rust_item(drain, "fn prepare_selected_nodeup_fanout(");
    for required in [
        "visit_residents",
        "monitor_nodes",
        "node_type.admits(is_hidden)",
        "try_reserve_exact(subscriber_count)",
        "next_route = usize::from(route_end != 0)",
        "by_name(\"net_kernel\")",
        "services.whereis_name(&name)",
    ] {
        assert!(
            prepare.contains(required),
            "missing snapshot law: {required}"
        );
    }
    assert_eq!(
        prepare.matches("visit_residents").count(),
        2,
        "subscriber capacity is counted before the exact snapshot is filled"
    );

    let apply = rust_item(drain, "fn apply_selected_nodeup_event(");
    let take = apply
        .find("pending_selected_nodeup.take()")
        .expect("the durable cursor is withdrawn once");
    let prepare_at = apply
        .find("prepare_selected_nodeup_fanout")
        .expect("the complete fan-out is prepared");
    let route = apply
        .find("destination.push(DistEvent::NodeUpShard")
        .expect("one sibling route is published");
    let mailbox = apply
        .find("publish_selected_message_build_plan")
        .expect("one mailbox destination is published");
    assert!(take < prepare_at && prepare_at < route && route < mailbox);

    let route_advance = apply[route..]
        .find("pending.next_route += 1")
        .map(|offset| route + offset)
        .expect("the sibling cursor advances after publication");
    let route_restore = apply[route_advance..]
        .find("pending_selected_nodeup = Some(pending)")
        .map(|offset| route_advance + offset)
        .expect("the advanced sibling cursor remains durable");
    assert!(route < route_advance && route_advance < route_restore);

    let subscriber_advance = apply[mailbox..]
        .find("pending.next_subscriber += 1")
        .map(|offset| mailbox + offset)
        .expect("the subscriber cursor advances after publication");
    assert!(mailbox < subscriber_advance);
    assert!(
        apply
            .matches("pending_selected_nodeup = Some(pending)")
            .count()
            >= 5
    );
    assert!(apply.matches("return Err(event)").count() >= 5);
}

#[test]
fn nodeup_dispatch_ends_every_borrow_before_transferring_the_fifo_front() {
    let drain = include_str!("../src/run_loop/drain.rs");
    let dispatch = rust_item(drain, "fn apply_selected_dist_event(");
    assert_eq!(
        dispatch
            .matches("let connection_id = *connection_id;")
            .count(),
        2,
        "primary and shard node-up events copy their scalar coordinates"
    );
    assert_eq!(
        dispatch.matches("let is_hidden = *is_hidden;").count(),
        2,
        "primary and shard node-up events copy their visibility bit"
    );
    for primary in ["true)", "false)"] {
        let call = format!(
            "self.apply_selected_nodeup_event(event, node, connection_id, is_hidden, {primary}"
        );
        assert!(
            dispatch.contains(&call),
            "the exact FIFO front must move only after its borrowed fields are copied"
        );
    }
}

#[test]
fn nodeup_builds_each_otp_message_shape_without_legacy_terms() {
    let drain = include_str!("../src/run_loop/drain.rs");
    let build = rust_item(drain, "fn prepare_selected_nodeup_message_plan(");
    for required in [
        "PreparedTermBuildPlan::build(0",
        "opts.is_bare()",
        "builder.tuple(&[nodeup, node])",
        "opts.info_map",
        "builder.ordered_atom_map",
        "builder.unsigned_integer(connection_id)",
        "Atom::known(\"undefined\")",
        "Atom::known(\"connection_id\")",
        "Atom::known(\"node_type\")",
        "builder.cons(pair, info)",
        "builder.tuple(&[nodeup, node, info])",
        "RegionSetTermBuildRejection::Allocation",
    ] {
        assert!(build.contains(required), "missing message law: {required}");
    }
    for forbidden in ["Term::", "OffHeapTerm", "ExecutionWord", "OwnedTerm"] {
        assert!(
            !build.contains(forbidden),
            "legacy message authority escaped: {forbidden}"
        );
    }

    let host = rust_item(drain, "fn prepare_selected_nodeup_host_plan(");
    assert!(host.contains("NODEUP_FORWARD_SENTINEL"));
    assert!(host.contains("PreparedTermBuildPlan::build(0"));
    assert!(!host.contains("Term::"));

    let selected = rust_item(drain, "fn apply_selected_dist_event(");
    for required in [
        "DistEvent::NodeUp",
        "DistEvent::NodeUpShard",
        "apply_selected_nodeup_event",
    ] {
        assert!(
            selected.contains(required),
            "missing live route: {required}"
        );
    }
    assert!(!selected.contains("apply_nodeup_to_subscribers"));
}

#[test]
fn nodeup_has_real_consumer_and_two_node_differential_evidence() {
    let consumer = include_str!("kernel_nodes_delivery.rs");
    for required in [
        "DistEvent::NodeUp",
        "MonitorNodesOpts::NATIVE_FULL",
        "Delivery::NodeUp",
        "info.connection_id",
        "NodeType::Visible",
    ] {
        assert!(
            consumer.contains(required),
            "missing consumer evidence: {required}"
        );
    }

    let differential =
        include_str!("../../dreamvm-acceptance/tests/pg_cross_node_multiscope_diff.rs");
    for required in [
        "Cross-node, MULTI-SCOPE",
        "OTP 29.0.5",
        "One real `dreamvm-cli daemon` (DREAM)",
        "nodeup",
        "DREAM's pg:get_members(alpha, g)",
        "C BEAM node",
    ] {
        assert!(
            differential.contains(required),
            "missing differential evidence: {required}"
        );
    }
}

#[test]
fn nodeup_rust_host_publication_uses_direct_roots_and_causal_fifo_evidence() {
    let kernel = include_str!("../src/process_kernel.rs");
    let publish = rust_item(kernel, "fn publish_selected_rust_host_mailbox_payload(");
    for required in [
        "active_identity(target)",
        "split_rust_host_gc_owner(target, directory)",
        "with_rust_host_gc_scope(",
        "RootCountPlan::rust_host(process)",
        "RootScope::split_rust_host",
        "RustHostRootInventory::new",
        "reserve_message_insertion",
        "cancel_message_insertion",
        "publish_reserved_messages",
        "PeerDisposition::Restore",
    ] {
        assert!(
            publish.contains(required),
            "missing direct RustHost publication law: {required}",
        );
    }
    assert!(
        !publish.contains("with_rust_host_action_gc_scope"),
        "a DistInbox front must not fabricate resident Action authority",
    );

    let causal = include_str!("selected_rust_host_dist_fifo.rs");
    for required in [
        "DistEvent::NodeUp",
        "DistEvent::RegSend",
        "test_force_next_selected_rust_host_mailbox_prepublication_refusal",
        "(Some((peer, Some(host.clone()))), 2, false)",
        "(None, 1, false)",
        "(None, 0, false)",
        "NODEUP_FORWARD_SENTINEL",
        "regsend_after_nodeup",
        "neither recovered FIFO entry replays",
    ] {
        assert!(
            causal.contains(required),
            "missing NodeUp-before-RegSend causal evidence: {required}",
        );
    }
}
