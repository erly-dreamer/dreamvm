//! Source laws for selected standalone fiber relationship effects.

use std::fs;
use std::path::{Path, PathBuf};

fn read(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path.as_ref())
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", path.as_ref().display()))
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("dreamvm-sched remains below <workspace>/crates")
        .to_path_buf()
}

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

fn position(source: &str, marker: &str) -> usize {
    source
        .find(marker)
        .unwrap_or_else(|| panic!("missing relationship step: {marker}"))
}

#[test]
fn relationship_holder_is_scalar_and_separate_from_term_materialization() {
    let root = workspace_root();
    let task = read(root.join("crates/dreamvm-sched/src/task.rs"));
    let holder = rust_item(&task, "pub(crate) enum PendingResidentFiberRelationship");
    for required in [
        "Link",
        "Unlink",
        "id: Option<u64>",
        "Monitor",
        "target:",
        "reference:",
        "Demonitor",
    ] {
        assert!(
            holder.contains(required),
            "missing holder field: {required}"
        );
    }
    for forbidden in ["Term", "ExecutionWord", "OwnedTerm", "OffHeap"] {
        assert!(
            !holder.contains(forbidden),
            "relationship holder retained term authority: {forbidden}"
        );
    }
    let materialization = rust_item(&task, "pub(crate) enum PendingResidentMaterialization");
    assert!(!materialization.contains("FiberRelationship"));
    let split = rust_item(&task, "pub(crate) fn split_gc_roots(");
    assert!(split.contains("pending_fiber_relationship"));
    assert!(split.contains("Option<PendingResidentFiberRelationship>"));
}

#[test]
fn remote_relationship_queues_reserve_before_publication() {
    let root = workspace_root();
    let table = read(root.join("crates/dreamvm-process/src/table.rs"));
    let monitor = rust_item(&table, "pub fn prepare_selected_dist_monitor(");
    assert!(monitor.contains("pending_dist_monitors.try_reserve(1)"));
    assert!(!monitor.contains("pending_dist_monitors.push"));
    let monitor_commit = rust_item(&table, "pub fn commit_selected_dist_monitor(");
    assert!(monitor_commit.contains("pending_dist_monitors.push"));

    let demonitor = rust_item(&table, "pub fn prepare_selected_dist_demonitor(");
    assert!(demonitor.contains("PreparedOwnedBatch::try_with_capacity(1)"));
    assert!(demonitor.contains("try_push_prepared"));
    let demonitor_commit = rust_item(&table, "pub fn commit_selected_dist_demonitor(");
    assert!(demonitor_commit.contains("commit_prepared"));

    let link = rust_item(&table, "pub fn prepare_selected_dist_link(");
    assert!(link.contains("pending_dist_links.try_reserve(1)"));
    assert!(!link.contains("pending_dist_links.push"));
    let link_commit = rust_item(&table, "pub fn commit_selected_dist_link(");
    assert!(link_commit.contains("pending_dist_links.push"));

    let unlink = rust_item(&table, "pub fn prepare_selected_dist_unlink(");
    assert!(unlink.contains("pending_dist_unlinks.try_reserve(1)"));
    assert!(!unlink.contains("pending_dist_unlinks.push"));
    let unlink_commit = rust_item(&table, "pub fn commit_selected_dist_unlink(");
    assert!(unlink_commit.contains("pending_dist_unlinks.push"));
}

#[test]
fn link_and_unlink_prepare_before_visibility_and_retain_the_unlink_id() {
    let root = workspace_root();
    let kernel = read(root.join("crates/dreamvm-sched/src/process_kernel.rs"));
    let settle = rust_item(
        &kernel,
        "pub(crate) fn settle_running_selected_fiber_relationship(",
    );
    let link = &settle[position(settle, "Pending::Link")..position(settle, "Pending::Unlink")];
    let remote_prepare = position(link, "prepare_selected_dist_link(");
    let remote_reserve = position(
        &link[remote_prepare..],
        "try_reserve_selected_process_link()",
    ) + remote_prepare;
    let origin_commit =
        position(&link[remote_reserve..], "commit_selected_process_link(") + remote_reserve;
    let remote_commit = position(
        &link[origin_commit..],
        "commit_selected_dist_link(admission)",
    ) + origin_commit;
    assert!(remote_prepare < remote_reserve);
    assert!(remote_reserve < origin_commit && origin_commit < remote_commit);
    assert!(link.contains("prepare_resident_delivery_route(&target)"));
    assert!(link.contains("route.prepare_dist_link(observer.clone())"));
    assert!(link.contains("commit_prepared_resident_signal_delivery("));

    let unlink = &settle[position(settle, "Pending::Unlink")..position(settle, "Pending::Monitor")];
    assert!(unlink.contains("id.unwrap_or_else(|| self.process().next_unlink_id())"));
    assert!(unlink.contains("id: Some(id)"));
    let remote_prepare = position(unlink, "prepare_selected_dist_unlink(");
    let origin_reserve = position(
        &unlink[remote_prepare..],
        "try_reserve_selected_process_unlink()",
    ) + remote_prepare;
    let origin_commit =
        position(&unlink[origin_reserve..], "commit_selected_process_unlink(") + origin_reserve;
    let remote_commit = position(
        &unlink[origin_commit..],
        "commit_selected_dist_unlink(admission)",
    ) + origin_commit;
    assert!(remote_prepare < origin_reserve);
    assert!(origin_reserve < origin_commit && origin_commit < remote_commit);
    assert!(unlink.contains("route.prepare_dist_unlink(observer.clone(), id)"));
    assert!(unlink.contains("take_selected_process_link(&target)"));
    assert!(!settle.contains("apply_process_link("));
    assert!(!settle.contains("apply_process_unlink("));
}

#[test]
fn monitor_prepares_every_fallback_before_relationship_visibility() {
    let root = workspace_root();
    let kernel = read(root.join("crates/dreamvm-sched/src/process_kernel.rs"));
    let settle = rust_item(
        &kernel,
        "pub(crate) fn settle_running_selected_fiber_relationship(",
    );
    let monitor = &settle[position(settle, "Pending::Monitor")..];
    let local = &monitor[position(monitor, "prepare_running_selected_fiber_monitor_noproc(")..];
    let noproc = position(local, "prepare_running_selected_fiber_monitor_noproc(");
    let origin_reserve = position(local, "try_reserve_selected_process_monitor_origin()");
    let target_reserve = position(local, "try_reserve_selected_process_monitor_target(false)");
    let origin_commit = position(local, "commit_selected_process_monitor_origin(");
    assert!(noproc < origin_reserve && origin_reserve < target_reserve);
    assert!(target_reserve < origin_commit);
    assert!(monitor.contains("prepare_process_monitor("));
    assert!(monitor.contains("commit_prepared_resident_signal_delivery("));
    assert!(monitor.contains("commit_selected_dist_monitor(admission)"));
    assert!(!settle.contains("apply_process_monitor("));
}

#[test]
fn demonitor_prepares_teardown_before_removing_the_origin() {
    let root = workspace_root();
    let kernel = read(root.join("crates/dreamvm-sched/src/process_kernel.rs"));
    let settle = rust_item(
        &kernel,
        "pub(crate) fn settle_running_selected_fiber_relationship(",
    );
    let demonitor = &settle[position(settle, "Pending::Demonitor")..];
    let remote_prepare = position(demonitor, "prepare_selected_dist_demonitor(");
    let remote_commit = position(demonitor, "commit_selected_dist_demonitor(admission)");
    let origin_remove = position(
        demonitor,
        "ResidentCallbackContext::commit_selected_process_demonitor(",
    );
    assert!(remote_prepare < remote_commit && remote_commit < origin_remove);
    assert!(demonitor.contains("prepare_process_demonitor("));
    assert!(demonitor.contains("commit_prepared_resident_signal_delivery("));
    assert!(demonitor.contains("FiberDeliver::Demonitored(active)"));
    assert!(!settle.contains("apply_process_demonitor("));

    let terminal = rust_item(&kernel, "fn commit_selected_process_demonitor(");
    assert!(terminal.contains("remove_incoming_monitor(monitor_ref)"));
    assert!(terminal.contains("commit_selected_process_demonitor_origin(monitor_ref, flush)"));
    assert!(terminal.contains("retire_selected_monitor_tag(observer, monitor_ref)"));
    assert!(
        position(terminal, "remove_incoming_monitor(monitor_ref)")
            < position(
                terminal,
                "commit_selected_process_demonitor_origin(monitor_ref, flush)",
            )
    );
    for forbidden in ["Term", "ExecutionWord", "ProcessHome"] {
        assert!(
            !terminal.contains(forbidden),
            "selected demonitor terminal exposes forbidden authority: {forbidden}"
        );
    }

    let process = read(root.join("crates/dreamvm-process/src/process.rs"));
    let origin = rust_item(&process, "pub fn commit_selected_process_demonitor_origin(");
    for required in [
        "monitors_out.remove(monitor_ref)",
        "priority_monitors_out.remove(monitor_ref)",
        "alias_monitors_out.remove(monitor_ref)",
        "remove_delivered_monitor_down(monitor_ref)",
        "flush_down_signal(monitor_ref)",
    ] {
        assert!(
            origin.contains(required),
            "missing origin cleanup: {required}"
        );
    }
    for forbidden in ["Term", "ExecutionWord", "ProcessHome"] {
        assert!(
            !origin.contains(forbidden),
            "selected origin cleanup exposes forbidden authority: {forbidden}"
        );
    }
}

#[test]
fn retry_blocks_poll_and_real_lifecycle_fixtures_cover_local_and_remote() {
    let root = workspace_root();
    let run_loop = read(root.join("crates/dreamvm-sched/src/run_loop/mod.rs"));
    let relationship = position(&run_loop, "task.pending_fiber_relationship.take()");
    let materialization = position(&run_loop, "task.pending_resident_materialization.take()");
    let yielding = position(&run_loop, "task.interp.has_resident_yielding_bif()");
    assert!(relationship < materialization && materialization < yielding);
    let drive = &run_loop[relationship..materialization];
    assert!(drive.contains("pending_fiber_relationship = Some(pending)"));
    assert!(drive.contains("FiberPark::Deliver(deliver)"));
    assert!(drive.contains("publish_pending_trap"));

    let drain = read(root.join("crates/dreamvm-sched/src/run_loop/drain.rs"));
    let desire = rust_item(&drain, "fn apply_fiber_desire(");
    assert!(desire.contains("PendingResidentFiberRelationship::Link"));
    assert!(desire.contains("PendingResidentFiberRelationship::Unlink"));
    assert!(desire.contains("PendingResidentFiberRelationship::Monitor"));
    assert!(desire.contains("PendingResidentFiberRelationship::Demonitor"));

    let fixtures = read(root.join("crates/dreamvm-sched/tests/fiber_effects.rs"));
    for fixture in [
        "fn fiber_links_monitors_and_demonitors_processes()",
        "fn fiber_remote_lifecycle_effects_use_distribution_queues()",
        "fn fiber_remote_lifecycle_effects_require_distribution()",
    ] {
        assert!(
            fixtures.contains(fixture),
            "missing real fixture: {fixture}"
        );
    }
}
