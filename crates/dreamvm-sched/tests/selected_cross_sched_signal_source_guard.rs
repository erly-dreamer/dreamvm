//! Source laws for selected cross-scheduler signal publication.

fn rust_item<'source>(source: &'source str, marker: &str) -> &'source str {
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
fn selected_scheduler_inbox_retries_one_exact_fifo_head() {
    let drain = include_str!("../src/run_loop/drain.rs");
    let inbox = rust_item(drain, "pub(super) fn drain_scheduler_inbox(");
    for required in [
        "sched_inbox_rx.take_front()",
        "apply_cross_sched_signal(signal)",
    ] {
        assert!(inbox.contains(required), "missing FIFO law: {required}");
    }

    let apply = rust_item(drain, "pub(crate) fn apply_cross_sched_signal(");
    assert!(apply.contains("apply_selected_cross_sched_delivery(signal)"));
    assert!(apply.contains("sched_inbox_rx.restore_front(signal)"));

    let resources = include_str!("../../dreamvm-resources/src/cross_sched.rs");
    let take = rust_item(resources, "pub fn take_front(&self) -> Option<T>");
    let restore = rust_item(resources, "pub fn restore_front(&self, entry: T)");
    assert!(take.contains(".restore_front(drained)"));
    assert!(restore.contains("restore_entry_front(entry)"));
}

#[test]
fn selected_delivery_switch_uses_only_resident_publication_recipes() {
    let drain = include_str!("../src/run_loop/drain.rs");
    let selected = rust_item(drain, "fn apply_selected_cross_sched_delivery(");
    for required in [
        "publish_selected_message_envelope",
        "publish_selected_cross_sched_exit",
        "publish_selected_cross_sched_monitor_down",
        "publish_selected_cross_sched_monitor",
        "publish_selected_dist_link",
        "publish_selected_dist_unlink",
        "publish_selected_dist_unlink_ack",
        "publish_selected_dist_demonitor",
        "publish_selected_dist_group_leader",
    ] {
        assert!(
            selected.contains(required),
            "missing selected publication: {required}"
        );
    }
    for forbidden in ["proc.push_signal", "Term::", "OffHeapTerm", ".into_term()"] {
        assert!(
            !selected.contains(forbidden),
            "selected delivery rebuilt a raw process signal: {forbidden}"
        );
    }

    let legacy = rust_item(drain, "fn apply_local_cross_sched_signal(");
    for arm in [
        "CrossSchedSignal::Send {",
        "CrossSchedSignal::Link {",
        "CrossSchedSignal::Unlink {",
        "CrossSchedSignal::UnlinkAck {",
        "CrossSchedSignal::Monitor {",
        "CrossSchedSignal::Demonitor {",
        "CrossSchedSignal::MonitorDown {",
        "CrossSchedSignal::Exit {",
        "CrossSchedSignal::GroupLeader {",
    ] {
        let guarded =
            format!("#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n            {arm}");
        assert!(
            legacy.contains(&guarded),
            "legacy arm lacks its adjacent default cfg: {arm}"
        );
    }
}

#[test]
fn selected_dead_monitor_publishes_qualified_noproc_down() {
    let kernel = include_str!("../src/process_kernel.rs");
    let monitor = rust_item(
        kernel,
        "pub(crate) fn publish_selected_cross_sched_monitor(",
    );
    for required in [
        "prepare_resident_delivery_route(target)",
        "CrossSchedMonitorObject::Pid(target.clone())",
        "OwnedTerm::portable_atom(erly_symbols::Atom::known(\"noproc\"))",
        "publish_selected_cross_sched_monitor_down",
    ] {
        assert!(monitor.contains(required), "missing noproc law: {required}");
    }

    let down = rust_item(
        kernel,
        "pub(crate) fn publish_selected_cross_sched_monitor_down(",
    );
    for required in [
        "rare.monitors_out.get(ref_)?",
        "selected_monitor_tags.contains_key(ref_)",
        "prepare_resident_delivery_route(target)",
        "ResidentSignalPublicationRecipe::down",
        "ResidentSignalPublicationRecipe::tagged_down",
        "insert(ref_.clone(), tag)",
        "commit_prepared_resident_signal_delivery",
    ] {
        assert!(down.contains(required), "missing DOWN law: {required}");
    }
    for forbidden in ["Signal::Down", "Term::", "OffHeapTerm", ".into_term()"] {
        assert!(
            !down.contains(forbidden),
            "selected DOWN rebuilt a raw process signal: {forbidden}"
        );
    }
}

#[test]
fn selected_exit_policy_preserves_owned_reasons_and_retirement() {
    let exit_policy = include_str!("../src/run_loop/exit_policy.rs");
    let selected = exit_policy
        .rfind("pub(super) fn close_owned_ports_with_reason(")
        .map(|start| &exit_policy[start..])
        .expect("selected owner-close terminal");
    let close = rust_item(selected, "pub(super) fn close_owned_ports_with_reason(");
    for required in [
        "prepare_close_ports_for_owner",
        "commit_contained(reason)",
        "committed.into_parts()",
        "closed.into_parts()",
        "unregister_port(&port)",
        "catch_unwind",
        "drop(port_data)",
        "resume_unwind(incident)",
    ] {
        assert!(
            close.contains(required),
            "missing selected port retirement law: {required}"
        );
    }

    let publish = rust_item(exit_policy, "fn publish_selected_node_teardown_exit(");
    for required in [
        "CrossSchedSignal::Exit",
        "publish_selected_cross_sched_exit",
        "SelectedInboundExitPublication::Retry",
        "sched_inbox_tx.send(event)",
        "sched_inbox_notify.notify_one()",
        "SelectedInboundExitPublication::Settled",
        "SelectedInboundExitPublication::Fatal",
        "retire_panic_contained(incident)",
    ] {
        assert!(
            publish.contains(required),
            "missing selected teardown publication law: {required}"
        );
    }
    for forbidden in ["Term::", "OffHeapTerm", "dreamvm_process::Signal::Exit"] {
        assert!(
            !publish.contains(forbidden),
            "selected teardown rebuilt a raw signal: {forbidden}"
        );
    }

    let teardown = rust_item(exit_policy, "pub(crate) fn deliver_node_teardown(");
    assert!(teardown.contains("try_route_cross_sched(routed_exit)"));
    assert_eq!(
        teardown
            .matches("publish_selected_node_teardown_exit(")
            .count(),
        2,
        "both local teardown paths use the selected terminal"
    );
}
