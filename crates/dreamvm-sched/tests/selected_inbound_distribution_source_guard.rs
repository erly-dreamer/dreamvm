//! Source guards for selected inbound distribution publication.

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

fn assert_no_raw_term_constructor(source: &str, label: &str) {
    let raw = source.match_indices("Term::").find(|(at, _)| {
        *at == 0
            || source
                .as_bytes()
                .get(at - 1)
                .is_none_or(|byte| !byte.is_ascii_alphanumeric() && *byte != b'_')
    });
    assert!(
        raw.is_none(),
        "{label} rebuilt a raw Term at byte {}",
        raw.map_or(0, |(at, _)| at)
    );
}

#[test]
fn selected_distribution_withdraws_and_restores_one_fifo_head() {
    let drain = include_str!("../src/run_loop/drain.rs");
    let entry = rust_item(drain, "pub(super) fn drain_dist_inbox(");
    for required in [
        "take_front()",
        "apply_selected_dist_event",
        "restore_front(event)",
    ] {
        assert!(entry.contains(required), "missing FIFO law: {required}");
    }

    let selected = rust_item(drain, "fn apply_selected_dist_event(");
    for required in [
        "DistEvent::Send",
        "DistEvent::RegSend",
        "DistEvent::AliasSend",
        "forward_dist_event_to_owner",
        "publish_selected_dist_message",
        "publish_selected_channel_alias_envelope",
        "DistEvent::Exit",
        "publish_selected_dist_exit",
        "DistEvent::RegExit",
        "DistEvent::AliasExit",
        "DistEvent::Link",
        "publish_selected_dist_link",
        "DistEvent::SetGroupLeader",
        "publish_selected_dist_group_leader",
        "DistEvent::MonitorP",
        "publish_selected_dist_monitor",
        "DistEvent::DemonitorP",
        "publish_selected_dist_demonitor",
        "DistEvent::MonitorPName",
        "publish_selected_dist_name_monitor",
        "DistEvent::DemonitorPName",
        "publish_selected_dist_name_demonitor",
        "DistEvent::MonitorPExit",
        "publish_selected_dist_monitor_exit",
        "publish_selected_dist_channel_monitor_exit",
        "DistEvent::Unlink",
        "publish_selected_dist_unlink",
        "DistEvent::UnlinkAck",
        "publish_selected_dist_unlink_ack",
        "gate_priority",
    ] {
        assert!(
            selected.contains(required),
            "missing selected route: {required}"
        );
    }
    assert!(!selected.contains("deliver_external_user"));
    assert!(!selected.contains("deliver_external_alias"));
    assert!(!selected.contains("OffHeapTerm"));
    assert!(!selected.contains(".into_term()"));

    let legacy_at = drain
        .find("pub fn apply_dist_events(")
        .expect("legacy batch applier remains for the default runtime");
    let cfg_at = drain[..legacy_at]
        .rfind("#[cfg(not(feature = \"term-heap-kernel-migration\"))]")
        .expect("legacy batch applier is default-only");
    assert!(legacy_at - cfg_at < 160);
}

#[test]
fn inbound_group_leader_reserves_identity_signal_before_fifo_advance() {
    let table = include_str!("../../dreamvm-process/src/table.rs");
    let prepare = rust_item(table, "pub fn prepare_dist_group_leader(");
    assert!(prepare.contains("PreparedResidentSignalBatch::try_identity"));
    assert!(prepare.contains("Signal::SetGroupLeader { new_leader }"));
    assert!(!prepare.contains("OffHeapTerm"));
    assert!(!prepare.contains("ExecutionWord"));

    let kernel = include_str!("../src/process_kernel.rs");
    let publish = rust_item(kernel, "pub(crate) fn publish_selected_dist_group_leader(");
    let route_at = publish
        .find("prepare_resident_delivery_route(target)")
        .expect("the exact destination route is reserved");
    let signal_at = publish
        .find("route.prepare_dist_group_leader(leader.clone())")
        .expect("the identity signal is sealed");
    let commit_at = publish
        .find("commit_selected_dist_relationship_delivery(delivery)")
        .expect("the prepared signal commits once");
    assert!(route_at < signal_at && signal_at < commit_at);
    assert!(publish.contains("SelectedInboundRelationshipPublication::Retry"));

    let drain = include_str!("../src/run_loop/drain.rs");
    let selected = rust_item(drain, "fn apply_selected_dist_event(");
    let group = selected
        .split("DistEvent::SetGroupLeader { to, leader } =>")
        .nth(1)
        .expect("selected group-leader arm")
        .split("DistEvent::MonitorP")
        .next()
        .expect("group-leader arm boundary");
    for required in [
        "forward_dist_event_to_owner(&event, to)",
        "publish_selected_dist_group_leader(to, leader)",
        "SelectedInboundRelationshipPublication::Retry =>",
        "Err(event)",
    ] {
        assert!(
            group.contains(required),
            "missing group-leader law: {required}"
        );
    }

    let differential = include_str!("../../dreamvm-node/tests/inbound_group_leader.rs");
    assert!(differential.contains("EPMD-backed peer"));
    assert!(differential.contains("DistMessage::GroupLeader"));
    assert!(differential.contains("Signal::SetGroupLeader"));
}

#[test]
fn inbound_busy_dist_port_retains_the_fifo_front_until_monitor_publication() {
    let port = include_str!("../../dreamvm-port/src/selected.rs");
    let plan = rust_item(port, "pub fn prepare_selected_busy_dist_port_plan(");
    assert!(plan.contains("prepare_selected_busy_monitor_plan"));
    assert!(plan.contains("Atom::known(\"busy_dist_port\")"));

    let drain = include_str!("../src/run_loop/drain.rs");
    let selected = rust_item(drain, "fn apply_selected_dist_event(");
    let busy = selected
        .split("DistEvent::BusyDistPort { sus_pid, dist_port } =>")
        .nth(1)
        .expect("selected busy distribution port arm")
        .split("_ => Err(event)")
        .next()
        .expect("busy distribution port arm boundary");
    for required in [
        "local_pid_key(sus_pid)",
        "is_local_port(dist_port)",
        "snapshot.busy_dist_port",
        "prepare_selected_busy_dist_port_plan",
        "publish_selected_message_build_plan(&monitor, plan, true)",
        "Err(_) => Err(event)",
    ] {
        assert!(busy.contains(required), "missing busy FIFO law: {required}");
    }
    for forbidden in ["OffHeapTerm", "build_busy_port_monitor_msg"] {
        assert!(
            !busy.contains(forbidden),
            "legacy busy monitor authority escaped: {forbidden}"
        );
    }
    assert_no_raw_term_constructor(busy, "selected busy monitor");

    let producer = include_str!("../../dreamvm-node/tests/daemon_busy_dist_drain.rs");
    for required in [
        "EPMD daemon",
        "node.drain_busy_dist_suspends(&tx)",
        "DistEvent::BusyDistPort { sus_pid, dist_port }",
        "one oversized send crossing +zdbbl",
    ] {
        assert!(
            producer.contains(required),
            "missing live busy producer evidence: {required}"
        );
    }
}

#[test]
fn busy_dist_suspend_and_resume_use_one_prepared_durable_cursor() {
    let owner = include_str!("../../dreamvm-process/src/resident_owner.rs");
    let suspend = rust_item(owner, "fn settle_selected_dist_port_suspend(");
    for required in [
        "busy_ports.contains(dist_port)",
        "busy_ports.try_reserve(1)",
        "try_reserve_selected_dist_port_park(dist_port)",
        "commit_selected_dist_port_park(sender.clone(), dist_port)",
        "process.status = ProcessStatus::Suspended",
    ] {
        assert!(
            suspend.contains(required),
            "missing prepared suspend law: {required}"
        );
    }
    let forward_reserve = suspend
        .find("busy_ports.try_reserve(1)")
        .expect("forward set is reserved");
    let reverse_reserve = suspend
        .find("try_reserve_selected_dist_port_park(dist_port)")
        .expect("reverse set is reserved");
    let status = suspend
        .find("process.status = ProcessStatus::Suspended")
        .expect("the sender changes membership");
    let reverse_commit = suspend
        .find("commit_selected_dist_port_park(sender.clone(), dist_port)")
        .expect("the reverse identity commits");
    assert!(forward_reserve < reverse_reserve);
    assert!(reverse_reserve < status && status < reverse_commit);

    let resume = rust_item(owner, "fn settle_selected_dist_port_resume_sender(");
    for required in [
        "pid_directory_handle()",
        "resolve_route(sender)",
        "ResolvedPidRouteState::Moving",
        "PreparedResidentPostleaseReconcile::release_dist_busy_hold",
        "prepare_postlease_reconcile(request)",
        "commit_selected_dist_port_resume(sender, dist_port)",
        "commit_postlease_reconcile(prepared)",
    ] {
        assert!(
            resume.contains(required),
            "missing prepared resume law: {required}"
        );
    }
    let resolve = resume
        .find("resolve_route(sender)")
        .expect("the exact sender route resolves first");
    let request = resume
        .find("PreparedResidentPostleaseReconcile::release_dist_busy_hold")
        .expect("the exact busy hold becomes one postlease request");
    let prepare = resume
        .find("prepare_postlease_reconcile(request)")
        .expect("the route-bound release prepares before mutation");
    let commit = resume
        .find("commit_postlease_reconcile(prepared)")
        .expect("the prepared release commits once");
    assert!(resolve < request && request < prepare && prepare < commit);
    assert!(
        resume.contains(
            "PidRouteRelation::NotLive\n                | PidRouteRelation::StaleGeneration\n                | PidRouteRelation::StaleProducer"
        ),
        "a vanished exact sender retires its reverse busy-port membership"
    );
    assert!(
        resume.contains("PidRouteRelation::Superseded { .. } | PidRouteRelation::UnexpectedMoving"),
        "a transient route change preserves the durable resume cursor"
    );

    let io = include_str!("../src/io.rs");
    let cursor = rust_item(io, "pub(crate) struct PendingSelectedDistPortResume");
    for field in [
        "dist_port:",
        "next_route:",
        "route_end:",
        "senders:",
        "next_sender:",
    ] {
        assert!(
            cursor.contains(field),
            "missing resume cursor field: {field}"
        );
    }

    let drain = include_str!("../src/run_loop/drain.rs");
    let selected = rust_item(drain, "fn apply_selected_dist_event(");
    for required in [
        "DistEvent::SuspendDistSender",
        "forward_dist_event_to_owner(&event, sus_pid)",
        "settle_selected_dist_port_suspend",
        "DistEvent::ResumeDistSenders",
        "DistEvent::ResumeDistSendersShard",
        "apply_selected_dist_port_resume",
    ] {
        assert!(
            selected.contains(required),
            "missing selected busy-dist route: {required}"
        );
    }

    let drive = rust_item(drain, "fn apply_selected_dist_port_resume(");
    for required in [
        "try_snapshot_selected_dist_port_parked",
        "DistEvent::ResumeDistSendersShard",
        "pending.next_route += 1",
        "pending.next_sender += 1",
        "settle_selected_dist_port_resume_sender",
        "pending_selected_dist_port_resume = Some(pending)",
        "return Err(event)",
    ] {
        assert!(drive.contains(required), "missing cursor law: {required}");
    }
    let route_effect = drive
        .find("destination.push(DistEvent::ResumeDistSendersShard")
        .expect("one sibling shard is published");
    let route_advance = drive
        .find("pending.next_route += 1")
        .expect("the sibling cursor advances");
    let sender_effect = drive
        .find("settle_selected_dist_port_resume_sender")
        .expect("one sender settles");
    let sender_advance = drive
        .find("pending.next_sender += 1")
        .expect("the sender cursor advances");
    assert!(route_effect < route_advance);
    assert!(sender_effect < sender_advance);

    let producer = include_str!("../../dreamvm-node/tests/daemon_busy_dist_live_suspend.rs");
    for required in [
        "EPMD daemon",
        "DistEvent::SuspendDistSender",
        "node.drain_busy_dist_resumes(&tx2)",
        "DistEvent::ResumeDistSenders",
    ] {
        assert!(
            producer.contains(required),
            "missing live busy-dist differential: {required}"
        );
    }
}

#[test]
fn inbound_pid_exit_reserves_builds_and_publishes_one_signal() {
    let process = include_str!("../../dreamvm-process/src/inbox.rs");
    let recipe = rust_item(process, "fn selected_exact_exit(");
    for required in [
        "SelectedInboundDistExitReasonKind::Normal",
        "SelectedInboundDistExitReasonKind::Kill",
        "SelectedInboundDistExitReasonKind::Abnormal",
        "ResidentSignalOwnedRoots::Batch(roots)",
        "trace.map(InboxSeqTraceTokenMetadata::into_metadata)",
        "normal_kills: false",
        "priority: false",
    ] {
        assert!(
            recipe.contains(required),
            "missing exit recipe law: {required}"
        );
    }
    assert!(!recipe.contains("OffHeapTerm"));
    assert!(!recipe.contains("ExecutionWord"));

    let local = rust_item(process, "pub fn selected_local_exit(");
    assert!(local.contains("Self::selected_exact_exit("));
    assert!(local.contains("ResidentSignalExitOrigin::LocalSource"));
    let inbound = rust_item(process, "pub fn selected_inbound_dist_exit(");
    assert!(inbound.contains("Self::selected_exact_exit("));
    assert!(inbound.contains("ResidentSignalExitOrigin::ValidatedInboundDistribution"));
    for wrapper in [local, inbound] {
        assert!(!wrapper.contains("OffHeapTerm"));
        assert!(!wrapper.contains("ExecutionWord"));
    }

    let kernel = include_str!("../src/process_kernel.rs");
    let publish = rust_item(kernel, "pub(crate) fn publish_selected_dist_exit(");
    for required in [
        "prepare_resident_delivery_route(target)",
        "roots.try_reserve_exact(role_count)",
        "build_selected_inbound_exit_role",
        "InboxSeqTraceTokenMetadata::new",
        "ResidentSignalPublicationRecipe::selected_inbound_dist_exit",
        "route.prepare_signal_recipe_recover(recipe)",
        "commit_prepared_resident_signal_delivery",
        "SelectedInboundExitPublication::Retry",
    ] {
        assert!(
            publish.contains(required),
            "missing exit terminal law: {required}"
        );
    }
    let route_at = publish
        .find("prepare_resident_delivery_route(target)")
        .expect("the exact destination route is reserved");
    let storage_at = publish
        .find("roots.try_reserve_exact(role_count)")
        .expect("the exact role storage is reserved");
    let build_at = publish
        .find("build_selected_inbound_exit_role")
        .expect("the immutable reason is built");
    let bind_at = publish
        .find("selected_inbound_dist_exit(")
        .expect("the purpose signal is bound");
    let commit_at = publish
        .find("commit_prepared_resident_signal_delivery")
        .expect("the signal commits once");
    assert!(route_at < storage_at && storage_at < build_at);
    assert!(build_at < bind_at && bind_at < commit_at);
    for forbidden in ["ProcessTable", "OffHeapTerm"] {
        assert!(
            !publish.contains(forbidden),
            "legacy exit path escaped: {forbidden}"
        );
    }
    assert_no_raw_term_constructor(publish, "selected inbound exit");

    let drain = include_str!("../src/run_loop/drain.rs");
    let selected = rust_item(drain, "fn apply_selected_dist_event(");
    assert!(selected.contains("DistEvent::Exit"));
    assert!(selected.contains("envelope.clone()"));
    assert!(selected.contains("SelectedInboundExitPublication::Retry => Err(event)"));

    let differential = include_str!("../../dreamvm-acceptance/tests/dist_exit_link_e2e.rs");
    assert!(differential.contains("Two real `dreamvm daemon` OS processes"));
    assert!(differential.contains("OTP 29.0.5"));
    assert!(differential.contains("exit(TargetOnN2, kill)"));
    assert!(differential.contains("receives `{'EXIT', Target, boom}`"));
}

#[test]
fn inbound_altact_exit_target_authority_is_one_snapshot() {
    let aliases = include_str!("../../dreamvm-process/src/alias_registry.rs");
    let resolve = rust_item(aliases, "pub fn selected_inbound_exit_target(");
    for required in [
        "self.alias_to_target.get(&key)",
        "AliasTarget::Pid(owner)",
        "wire_priority && self.priority_aliases.contains(&key)",
    ] {
        assert!(
            resolve.contains(required),
            "missing alias target law: {required}"
        );
    }
    assert!(!resolve.contains("AliasTarget::Channel("));

    let table = include_str!("../../dreamvm-process/src/table.rs");
    let snapshot = rust_item(table, "pub fn resolve_selected_inbound_alias_exit(");
    assert_eq!(snapshot.matches(".read()").count(), 1);
    assert!(snapshot.contains("selected_inbound_exit_target(alias, wire_priority)"));
    assert!(snapshot.contains("SelectedInboundAliasExitTarget { owner, priority }"));

    let inbox = include_str!("../../dreamvm-process/src/inbox.rs");
    let recipe = rust_item(inbox, "pub fn selected_inbound_dist_alias_exit(");
    assert!(recipe.contains("selected_inbound_dist_exit(from, reason, roots, trace, false)"));
    assert!(recipe.contains("*recipe_priority = priority"));
    assert!(!recipe.contains("OffHeapTerm"));
    assert!(!recipe.contains("ExecutionWord"));

    let kernel = include_str!("../src/process_kernel.rs");
    let publish = rust_item(kernel, "pub(crate) fn publish_selected_dist_exit(");
    assert!(publish.contains("SelectedInboundExitTargetKind::Process"));
    assert!(publish.contains("SelectedInboundExitTargetKind::Alias { priority }"));
    assert!(publish.contains("selected_inbound_dist_alias_exit"));
    assert!(!publish.contains("OffHeapTerm"));
    assert_no_raw_term_constructor(publish, "selected inbound alias exit");

    let drain = include_str!("../src/run_loop/drain.rs");
    let selected = rust_item(drain, "fn apply_selected_dist_event(");
    for required in [
        "DistEvent::RegExit",
        "atom_table.by_name(name)",
        "services.whereis_name(&name)",
        "DistEvent::AliasExit",
        "resolve_selected_inbound_alias_exit(alias, *priority)",
        "SelectedInboundExitTargetKind::Alias { priority }",
        "SelectedInboundExitPublication::Retry => Err(event)",
    ] {
        assert!(
            selected.contains(required),
            "missing live ALTACT exit join: {required}"
        );
    }

    let differential =
        include_str!("../../dreamvm-acceptance/tests/cross_node_exit_named_alias_diff.rs");
    assert!(differential.contains("OTP 29.0.5"));
    assert!(differential.contains("cross_node_exit_named_alias_matches_cbeam"));
    assert!(differential.contains("custom_named_reason"));
    assert!(differential.contains("custom_alias_reason"));
}

#[test]
fn inbound_unlink_family_preserves_ack_and_idempotence_ordering() {
    let process = include_str!("../../dreamvm-process/src/table.rs");
    let unlink = rust_item(process, "pub fn prepare_dist_unlink(");
    assert!(unlink.contains("PreparedResidentSignalBatch::try_identity"));
    assert!(unlink.contains("crate::Signal::Unlink"));
    assert!(unlink.contains("from"));
    assert!(unlink.contains("id"));
    let ack = rust_item(process, "pub fn prepare_dist_unlink_ack(");
    assert!(ack.contains("PreparedResidentSignalBatch::try_identity"));
    assert!(ack.contains("crate::Signal::UnlinkAck"));
    assert!(ack.contains("from"));
    assert!(ack.contains("id"));

    let kernel = include_str!("../src/process_kernel.rs");
    let publish = rust_item(kernel, "pub(crate) fn publish_selected_dist_unlink(");
    let publish_ack = rust_item(kernel, "pub(crate) fn publish_selected_dist_unlink_ack(");
    for (item, route) in [
        (publish, "route.prepare_dist_unlink(remote.clone(), id)"),
        (
            publish_ack,
            "route.prepare_dist_unlink_ack(remote.clone(), id)",
        ),
    ] {
        assert!(item.contains("prepare_resident_delivery_route(target)"));
        assert!(
            item.contains(route),
            "missing exact relationship route: {route}"
        );
        assert!(item.contains("commit_selected_dist_relationship_delivery(delivery)"));
        assert!(item.contains("SelectedInboundRelationshipPublication::Retry"));
        assert!(!item.contains("ProcessTable"));
        assert!(!item.contains("OffHeapTerm"));
        assert_no_raw_term_constructor(item, "selected unlink publication");
    }

    let client = include_str!("../../dreamvm-distribution/src/client.rs");
    let route = rust_item(client, "pub async fn route_events_to_inbox(");
    let remove_at = route
        .find("self.dist_links.remove")
        .expect("the connection removes its link half before admission");
    let admit_at = route
        .find("collect_dist_events_for_recipient")
        .expect("the event enters the durable scheduler FIFO");
    let ack_at = route
        .find("self.dispatch_control(DistMessage::UnlinkIdAck")
        .expect("the connection emits the exact correlated acknowledgement");
    assert!(remove_at < admit_at && admit_at < ack_at);

    let differential = include_str!("../../dreamvm-acceptance/tests/dist_exit_link_e2e.rs");
    assert!(differential.contains("dist_exit_link/exit_link.oracle"));
    assert!(differential.contains("OTP 29.0.5"));
    assert!(differential.contains("drv:unlink_remote/1"));
    assert!(differential.contains("unlink-id handshake severed the link"));
}

#[test]
fn inbound_link_prepares_both_terminal_outcomes_before_publication() {
    let process = include_str!("../../dreamvm-process/src/table.rs");
    let route = rust_item(process, "pub fn prepare_dist_link(");
    assert!(route.contains("PreparedResidentSignalBatch::try_identity"));
    assert!(route.contains("crate::Signal::Link"));
    assert!(route.contains("from"));

    let reserve = rust_item(process, "pub fn prepare_dist_relationship_noproc(");
    assert!(reserve.contains("PreparedOwnedBatch::try_with_capacity(1)"));
    assert!(reserve.contains("batch.push_prepared(pending)"));

    let kernel = include_str!("../src/process_kernel.rs");
    let publish = rust_item(kernel, "pub(crate) fn publish_selected_dist_link(");
    for required in [
        "prepare_dist_relationship_noproc(pending)",
        "prepare_resident_delivery_route(target)",
        "route.prepare_dist_link(remote.clone())",
        "commit_prepared_resident_signal_delivery",
        "commit_dist_relationship_noproc(noproc)",
        "SelectedInboundRelationshipPublication::Retry",
    ] {
        assert!(publish.contains(required), "missing link law: {required}");
    }
    let noproc_at = publish
        .find("prepare_dist_relationship_noproc(pending)")
        .expect("noproc output is reserved");
    let route_at = publish
        .find("prepare_resident_delivery_route(target)")
        .expect("the stable destination route is prepared");
    let commit_at = publish
        .find("commit_prepared_resident_signal_delivery")
        .expect("the identity signal commits once");
    assert!(noproc_at < route_at && route_at < commit_at);
    assert!(!publish.contains("ProcessTable"));
    assert!(!publish.contains("OffHeapTerm"));
    assert_no_raw_term_constructor(publish, "selected link publication");
}

#[test]
fn inbound_monitors_reserve_exact_relationship_outcomes_before_publication() {
    let process = include_str!("../../dreamvm-process/src/table.rs");
    let monitor = rust_item(process, "pub fn prepare_process_monitor(");
    assert!(monitor.contains("prepare_process_monitor_with_name(ref_id, by, None)"));
    let monitor_with_name = rust_item(process, "pub fn prepare_process_monitor_with_name(");
    assert!(monitor_with_name.contains("PreparedResidentSignalBatch::try_identity"));
    assert!(monitor_with_name.contains("crate::Signal::Monitor"));
    assert!(monitor_with_name.contains("ref_id"));
    assert!(monitor_with_name.contains("by"));
    assert!(monitor_with_name.contains("registered_name"));
    let demonitor = rust_item(process, "pub fn prepare_process_demonitor(");
    assert!(demonitor.contains("PreparedResidentSignalBatch::try_identity"));
    assert!(demonitor.contains("crate::Signal::Demonitor"));
    assert!(demonitor.contains("ref_id"));

    let bind = rust_item(process, "pub fn prepare_inbound_dist_name_monitor_bind(");
    assert_eq!(bind.matches("try_reserve(1)").count(), 2);
    assert!(bind.contains("registry.contains_key(&key)"));
    assert!(bind.contains("PreparedDistNameMonitorBindFailure::Occupied"));
    assert!(bind.contains("registry.insert(key.clone(), target.clone())"));
    let rollback = rust_item(process, "impl Drop for PreparedDistNameMonitorBind");
    assert!(rollback.contains("registry.remove(&key)"));
    assert!(rollback.contains("target == &self.target"));

    let kernel = include_str!("../src/process_kernel.rs");
    let pid_monitor = rust_item(kernel, "pub(crate) fn publish_selected_dist_monitor(");
    for required in [
        "prepare_dist_relationship_noproc(pending)",
        "prepare_resident_delivery_route(target)",
        "route.prepare_process_monitor(ref_.clone(), watcher.clone())",
        "commit_prepared_resident_signal_delivery",
        "commit_dist_relationship_noproc(noproc)",
        "SelectedInboundRelationshipPublication::Retry",
    ] {
        assert!(
            pid_monitor.contains(required),
            "missing pid-monitor law: {required}"
        );
    }
    let noproc_at = pid_monitor
        .find("prepare_dist_relationship_noproc(pending)")
        .expect("the monitor noproc is allocation-complete");
    let route_at = pid_monitor
        .find("prepare_resident_delivery_route(target)")
        .expect("the monitor target route is stable");
    let commit_at = pid_monitor
        .find("commit_prepared_resident_signal_delivery")
        .expect("the monitor signal commits once");
    assert!(noproc_at < route_at && route_at < commit_at);

    let name_monitor = rust_item(kernel, "pub(crate) fn publish_selected_dist_name_monitor(");
    for required in [
        "PendingDistRelationshipNoproc::MonitorName",
        "prepare_dist_relationship_noproc(pending)",
        "prepare_inbound_dist_name_monitor_bind",
        "PreparedDistNameMonitorBindFailure::Storage",
        "PreparedDistNameMonitorBindFailure::Occupied",
        "prepare_resident_delivery_route(&target)",
        "route.prepare_process_monitor(ref_.clone(), watcher.clone())",
        "commit_inbound_dist_name_monitor_bind(binding)",
        "commit_dist_relationship_noproc(noproc)",
    ] {
        assert!(
            name_monitor.contains(required),
            "missing name-monitor law: {required}"
        );
    }
    let name_noproc_at = name_monitor
        .find("prepare_dist_relationship_noproc(pending)")
        .expect("the name-monitor noproc is reserved first");
    let bind_at = name_monitor
        .find("prepare_inbound_dist_name_monitor_bind")
        .expect("the exact ref binding is reserved");
    let name_route_at = name_monitor
        .find("prepare_resident_delivery_route(&target)")
        .expect("the name target route is stable");
    let name_commit_at = name_monitor
        .find("commit_prepared_resident_signal_delivery")
        .expect("the name monitor signal commits once");
    assert!(name_noproc_at < bind_at && bind_at < name_route_at);
    assert!(name_route_at < name_commit_at);
    assert!(!name_monitor.contains("bind_inbound_dist_name_monitor"));

    let name_demonitor = rust_item(
        kernel,
        "pub(crate) fn publish_selected_dist_name_demonitor(",
    );
    let lookup_at = name_demonitor
        .find("inbound_dist_name_monitor_target")
        .expect("the original target is selected by exact ref");
    let route_at = name_demonitor
        .find("prepare_resident_delivery_route(&target)")
        .expect("the original target route is stable");
    let remove_at = name_demonitor
        .find("commit_inbound_dist_name_demonitor")
        .expect("the exact ref binding retires after route preparation");
    let publish_at = name_demonitor
        .find("commit_selected_dist_relationship_delivery(delivery)")
        .expect("the prepared demonitor commits once");
    assert!(lookup_at < route_at && route_at < remove_at && remove_at < publish_at);
    for item in [pid_monitor, name_monitor, name_demonitor] {
        assert!(!item.contains("ProcessTable"));
        assert!(!item.contains("OffHeapTerm"));
        assert_no_raw_term_constructor(item, "selected monitor publication");
    }

    let node = include_str!("../../dreamvm-node/src/driver.rs");
    let flush = rust_item(node, "pub(crate) async fn flush_dist_relationship_noprocs(");
    assert!(flush.contains("PendingDistRelationshipNoproc::MonitorName"));
    assert!(flush.contains("send_queued_monitor_noproc(watcher, ref_)"));

    let wire = include_str!("../../dreamvm-acceptance/tests/multi_peer_remote_monitor.rs");
    assert!(wire.contains("registered_name_monitor_lifecycle_is_ref_owned"));
    assert!(wire.contains("DOP_MONITOR_P"));
    assert!(wire.contains("DOP_DEMONITOR_P"));
    assert!(wire.contains("real distribution connection"));
    let differential =
        include_str!("../../dreamvm-acceptance/tests/cross_node_alias_demonitor_diff.rs");
    assert!(differential.contains("OTP 29.0.5"));
    assert!(differential.contains("cross_node_alias_demonitor_matches_cbeam"));
    assert!(differential.contains("dream_demon, cbeam_demon"));
}

#[test]
fn inbound_monitor_exit_qualifies_one_exact_origin_or_channel_terminal() {
    let process = include_str!("../../dreamvm-process/src/table.rs");
    let prepare = rust_item(process, "pub fn prepare_selected_channel_monitor_down(");
    assert!(prepare.contains("reserve_selected_channel_alias(alias)"));
    assert!(prepare.contains("PreparedSelectedChannelMonitorDown"));
    let commit = rust_item(process, "pub fn commit_selected_channel_monitor_down(");
    let pending_at = commit
        .find("cancel_pending_off_vm_remote_channel_monitor(&alias)")
        .expect("pending monitor state retires");
    let established_at = commit
        .find("established_off_vm_remote_channel_monitors.remove")
        .expect("established monitor state retires");
    let route_at = commit
        .find("reservation.commit()")
        .expect("the exact callback route commits");
    assert!(pending_at < route_at && established_at < route_at);

    let kernel = include_str!("../src/process_kernel.rs");
    let process_down = rust_item(kernel, "pub(crate) fn publish_selected_dist_monitor_exit(");
    for required in [
        "monitors_out.get(ref_)",
        "OutgoingMonitorTarget::Pid(stored)",
        "OutgoingMonitorTarget::Name { name, node, .. }",
        "publish_selected_dist_monitor_exit_object(target, ref_, object, reason, tagged)",
    ] {
        assert!(
            process_down.contains(required),
            "missing process DOWN qualification law: {required}"
        );
    }
    let qualify_at = process_down
        .find("monitors_out.get(ref_)")
        .expect("the exact origin qualifies first");
    let object_at = process_down
        .find("let object = match (origin, from)")
        .expect("the wire object must match the retained origin");
    let delegate_at = process_down
        .find("publish_selected_dist_monitor_exit_object(target, ref_, object, reason, tagged)")
        .expect("the qualified object enters one publication terminal");
    assert!(qualify_at < object_at && object_at < delegate_at);

    let process_down_terminal = rust_item(kernel, "fn publish_selected_dist_monitor_exit_object(");
    for required in [
        "prepare_resident_delivery_route(target)",
        "OwnedTermCohort::reserve_exact_storage(1)",
        "build_selected_inbound_monitor_reason(reason)",
        "ResidentSignalPublicationRecipe::down",
        "commit_prepared_resident_signal_delivery",
        "SelectedInboundMonitorExitPublication::Retry",
    ] {
        assert!(
            process_down_terminal.contains(required),
            "missing process DOWN terminal law: {required}"
        );
    }
    let destination_at = process_down_terminal
        .find("prepare_resident_delivery_route(target)")
        .expect("the stable observer route is reserved first");
    let storage_at = process_down_terminal
        .find("OwnedTermCohort::reserve_exact_storage(1)")
        .expect("the reason cohort reserves before build");
    let build_at = process_down_terminal
        .find("build_selected_inbound_monitor_reason(reason)")
        .expect("the canonical reason builds once");
    let publish_at = process_down_terminal
        .find("commit_prepared_resident_signal_delivery")
        .expect("the DOWN signal publishes once");
    assert!(destination_at < storage_at && storage_at < build_at && build_at < publish_at);

    let channel_down = rust_item(
        kernel,
        "pub(crate) fn publish_selected_dist_channel_monitor_exit(",
    );
    let reserve_at = channel_down
        .find("prepare_selected_channel_monitor_down(ref_)")
        .expect("the channel route reserves before reason build");
    let build_at = channel_down
        .find("build_selected_inbound_monitor_reason(reason)")
        .expect("the channel reason builds under zero-root authority");
    let cleanup_at = channel_down
        .find("commit_selected_channel_monitor_down(prepared)")
        .expect("monitor bookkeeping commits before callback");
    let callback_at = channel_down
        .find("sender.server_down_owned(reason)")
        .expect("only one owned reason reaches the callback");
    assert!(reserve_at < build_at && build_at < cleanup_at && cleanup_at < callback_at);
    for item in [process_down, process_down_terminal, channel_down] {
        assert!(!item.contains("ProcessTable"));
        assert!(!item.contains("OffHeapTerm"));
        assert_no_raw_term_constructor(item, "selected monitor-exit publication");
    }

    let drain = include_str!("../src/run_loop/drain.rs");
    let selected = rust_item(drain, "fn apply_selected_dist_event(");
    assert!(selected.contains("DistEvent::MonitorPExit"));
    assert!(selected.contains("SelectedInboundMonitorExitPublication::Retry"));
    assert!(selected.contains("Err(event)"));

    let wire = include_str!("../../dreamvm-acceptance/tests/multi_peer_remote_monitor.rs");
    assert!(wire.contains("real distribution connection"));
    assert!(wire.contains("registered_name_monitor_lifecycle_is_ref_owned"));
    assert!(wire.contains("DOP_MONITOR_P_EXIT"));
    let differential =
        include_str!("../../dreamvm-acceptance/tests/cross_node_alias_demonitor_diff.rs");
    assert!(differential.contains("OTP 29.0.5"));
    assert!(differential.contains("cross_node_alias_demonitor_matches_cbeam"));
}

#[test]
fn channel_alias_holds_destination_authority_through_owned_publication() {
    let kernel = include_str!("../src/process_kernel.rs");
    let publish = rust_item(
        kernel,
        "pub(crate) fn publish_selected_channel_alias_envelope(",
    );
    for required in [
        "reserve_selected_channel_alias(alias)",
        "OwnedMessagePayload::Etf(payload)",
        "payload.prepare_plan()",
        "ProcessHeap::build_off_vm_owned_plan",
        "drop(token)",
        "reservation.commit()",
        "sender.send_owned(owned)",
        "SelectedInboundChannelAliasPublication::Retry",
        "failure.is_postcommit()",
    ] {
        assert!(
            publish.contains(required),
            "missing channel publication law: {required}"
        );
    }
    assert!(!publish.contains("OffHeapTerm"));
    assert_no_raw_term_constructor(publish, "selected channel-alias publication");

    let reserve_at = publish
        .find("reserve_selected_channel_alias(alias)")
        .expect("the exact one-shot route is reserved");
    let build_at = publish
        .find("ProcessHeap::build_off_vm_owned_plan")
        .expect("the canonical payload builds under the zero-root terminal");
    let token_at = publish
        .rfind("drop(token)")
        .expect("the transported token retires before the external effect");
    let commit_at = publish
        .rfind("reservation.commit()")
        .expect("the reserved route commits once");
    let send_at = publish
        .find("sender.send_owned(owned)")
        .expect("only canonical owned payload reaches the channel");
    assert!(reserve_at < build_at);
    assert!(build_at < token_at && token_at < commit_at && commit_at < send_at);

    let drain = include_str!("../src/run_loop/drain.rs");
    let selected = rust_item(drain, "fn apply_selected_dist_event(");
    assert!(selected.contains("SelectedInboundChannelAliasPublication::Retry"));
    assert!(selected.contains("Err(event)"));
}

#[test]
fn payload_and_sequence_label_publish_as_one_destination_transaction() {
    let etf = include_str!("../../dreamvm-etf/src/selected_decode.rs");
    let pair = rust_item(etf, "pub fn prepare_mailbox_payload_and_label_plan(");
    assert_eq!(pair.matches("stage_value(builder)").count(), 2);
    assert!(pair.contains("builder.tuple(&[payload, label])"));
    assert!(pair.contains("builder.select_result(pair)"));

    let kernel = include_str!("../src/process_kernel.rs");
    let envelope = rust_item(kernel, "pub(crate) fn publish_selected_message_envelope(");
    for required in [
        "OwnedMessagePayload::Etf(payload), StagedToken::InstallEtf(token)",
        "prepare_mailbox_payload_and_label_plan",
        "InboxSeqTraceTokenMetadata::new",
        "SelectedMailboxPayload::BuildPair(plan)",
        "InboxMessageTokenPurpose::Install(metadata)",
    ] {
        assert!(
            envelope.contains(required),
            "missing pair adapter: {required}"
        );
    }
    assert!(!envelope.contains("OffHeapTerm"));

    let publication = rust_item(kernel, "fn publish_selected_mailbox_payload(");
    assert!(publication.contains("let output_count = 1 + usize::from(token_has_label)"));
    assert_eq!(publication.matches("reserve_message_insertion").count(), 2);
    assert_eq!(
        publication
            .matches("install_selected_built_mailbox_pair")
            .count(),
        2
    );
    assert_eq!(publication.matches("publish_reserved_messages").count(), 2);
    let reserve_at = publication
        .find("reserve_message_insertion")
        .expect("publication reserves the exact mailbox position");
    let install_at = publication
        .find("install_selected_built_mailbox_pair")
        .expect("publication installs the pair");
    let publish_at = publication
        .find("publish_reserved_messages")
        .expect("publication commits the reserved message");
    assert!(reserve_at < install_at && install_at < publish_at);

    let install = rust_item(kernel, "fn install_selected_built_mailbox_pair");
    assert!(install.contains("let output: &mut [ExecutionWord; 2]"));
    assert!(install.contains("heap_scope.prepare_term_build"));
    assert!(install.contains(".unpack_built_tuple_into(built, output)"));
}

#[test]
fn receiver_alias_authority_only_gates_metadata() {
    let resources = include_str!("../../dreamvm-resources/src/cross_sched.rs");
    let gate = rust_item(resources, "pub fn gate_priority(");
    assert!(gate.contains("self.priority &= allowed"));
    assert!(!gate.contains("self.payload.clone"));
    assert!(!gate.contains("self.token.clone"));
}
