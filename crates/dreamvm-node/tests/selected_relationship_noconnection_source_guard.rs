//! Source conservation contract for selected relationship setup failures.

fn between<'source>(source: &'source str, start: &str, end: &str) -> &'source str {
    let start = source.find(start).expect("guard start marker");
    let tail = &source[start..];
    let end = tail.find(end).expect("guard end marker");
    &tail[..end]
}

#[test]
fn selected_driver_enqueues_rootless_noconnection_events() {
    let driver = include_str!("../src/driver.rs");

    let monitors = between(
        driver,
        "pub(crate) async fn flush_dist_monitors(",
        "/// Bind inbound registered-name monitors",
    );
    assert!(monitors.contains("publish_selected_noconnection_monitor_exit("));

    let links = between(
        driver,
        "fn deliver_noconnection_link_exit(",
        "/// Drain `pending_dist_exits`",
    );
    assert!(links.contains("SelectedEtfExitReason::Noconnection"));
    assert!(links.contains("SelectedEtfExitEnvelope::new("));
    assert!(links.contains("scheduler.dist_inbox_sender().push(DistEvent::Exit"));
    assert!(links.contains("scheduler.dist_inbox_notify().notify_one()"));

    let spawn_monitors = between(
        driver,
        "pub(crate) async fn flush_dist_spawn_monitors(",
        "/// Reconcile distributed-spawn links",
    );
    assert!(spawn_monitors.contains("publish_selected_noconnection_monitor_exit("));

    let monitor_publication = between(
        driver,
        "fn publish_selected_noconnection_monitor_exit(",
        "/// Reconcile distributed-spawn links",
    );
    assert!(monitor_publication.contains("dist_inbox_sender()"));
    assert!(monitor_publication.contains("push(DistEvent::MonitorPExit"));
    assert!(monitor_publication.contains("SelectedEtfExitReason::Noconnection"));
    assert!(monitor_publication.contains("dist_inbox_notify().notify_one()"));
    assert!(!monitor_publication.contains("OffHeapTerm"));
    assert!(!monitor_publication.contains("Term::"));
}

#[test]
fn selected_scheduler_retains_each_relationship_event_fifo_head_on_retry() {
    let drain = include_str!("../../dreamvm-sched/src/run_loop/drain.rs");
    let inbox = between(
        drain,
        "pub(super) fn drain_dist_inbox(&mut self)",
        "pub(super) fn drain_scheduler_inbox(&mut self) -> bool",
    );
    assert!(inbox.contains("dist_inbox_rx.take_front()"));
    assert!(inbox.contains("apply_selected_dist_event(event)"));
    assert!(inbox.contains("dist_inbox_rx.restore_front(event)"));

    let apply = between(
        drain,
        "fn apply_selected_dist_event(&mut self, event: DistEvent)",
        "fn prepare_selected_nodedown_fanout(",
    );
    let exit = between(apply, "DistEvent::Exit {", "DistEvent::Link {");
    assert!(exit.contains("publish_selected_dist_exit("));
    assert!(exit.contains("SelectedInboundExitPublication::Retry => Err(event)"));

    let monitor = between(
        apply,
        "DistEvent::MonitorPExit {",
        "DistEvent::SpawnRequest {",
    );
    assert!(monitor.contains("publish_selected_dist_monitor_exit("));
    assert!(monitor.contains("SelectedInboundMonitorExitPublication::Retry"));
    assert!(monitor.contains("Err(event)"));
}
