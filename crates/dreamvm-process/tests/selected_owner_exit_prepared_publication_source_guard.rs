//! Source guards for allocation-complete selected owner-exit publication.

use std::fs;
use std::path::Path;

fn source(name: &str) -> String {
    fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join(name))
        .unwrap_or_else(|error| panic!("failed to read process source {name}: {error}"))
}

fn declaration_body<'source>(source: &'source str, declaration: &str) -> &'source str {
    let start = source
        .find(declaration)
        .unwrap_or_else(|| panic!("missing declaration: {declaration}"));
    let body_start = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .expect("declaration body must open");
    let mut depth = 0usize;
    for (offset, byte) in source.as_bytes()[body_start..].iter().enumerate() {
        match *byte {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return &source[start..body_start + offset + 1];
                }
            }
            _ => {}
        }
    }
    panic!("declaration body must close: {declaration}")
}

#[test]
fn signal_and_arrival_notice_hold_both_admissions_until_durable() {
    let inbox = source("inbox.rs");
    let owner = source("resident_owner.rs");
    let table = source("table.rs");
    let admission = declaration_body(&inbox, "pub(crate) struct PreparedResidentSignalCommit");
    assert!(admission.contains("MutexGuard"));
    let admission_drop = declaration_body(&inbox, "impl Drop for PreparedResidentSignalCommit");
    let unlock_at = admission_drop
        .find("drop(self.staged.take())")
        .expect("producer admission unlocks explicitly");
    let payload_at = admission_drop
        .find("drop(self.batch.take())")
        .expect("rejected signal is destroyed explicitly");
    assert!(unlock_at < payload_at);

    let commit = declaration_body(&table, "fn commit_selected_owner_exit_publication(");
    let routed_at = commit
        .find("SelectedOwnerExitWake::Routed {")
        .expect("publication retains a routed arm");
    let routed = &commit[routed_at..];
    let batch_at = routed
        .find("sender.begin_prepared_commit(batch)")
        .expect("publication holds prepared arrival-notice capacity");
    let signal_prepare_at = routed
        .find("producer.begin_prepared_resident_signal_commit(signal)")
        .expect("publication holds producer admission");
    let rejected = &routed[signal_prepare_at
        ..routed
            .find("let claim = signal_commit.commit();")
            .expect("signal publication remains explicit")];
    assert!(rejected.contains("Err(signal) =>"));
    assert!(rejected.contains("signal.into_uncommitted_entry()"));
    assert!(rejected.contains("retire_unpublished_selected_signal_entry("));
    let signal_at = routed
        .find("signal_commit.commit()")
        .expect("publication commits the signal");
    let notice_conversion_at = routed
        .find("claim.into_notice(route, action)")
        .expect("the exact wake claim becomes one arrival notice");
    let notice_at = routed
        .find("notice_commit.try_push_prepared(notice)")
        .expect("the arrival notice consumes prepared capacity");
    let notice_commit_at = routed
        .find("notice_commit.commit()")
        .expect("publication commits the paired arrival notice");
    let activity_at = notice_commit_at
        + routed[notice_commit_at..]
            .find("outbox.record_activity()")
            .expect("the durable arrival advances source activity");
    let notify_at = routed
        .find("finish_prepared_arrival_notice(home)")
        .expect("publication notifies after durable commit");
    assert!(batch_at < signal_prepare_at && signal_prepare_at < signal_at);
    assert!(signal_at < notice_conversion_at && notice_conversion_at < notice_at);
    assert!(notice_at < notice_commit_at && notice_commit_at < activity_at);
    assert!(activity_at < notify_at);
    assert!(!routed.contains("signal_commit.abort()"));
    assert!(!owner.contains("fn stage_resident_signal_recipe("));
    assert!(!owner.contains("fn stage_resident_identity_signal("));
}

#[test]
fn close_tail_uses_only_prepared_batches_and_preclose_cleanup_snapshots() {
    let table = source("table.rs");
    let snapshot = declaration_body(&table, "struct SelectedOwnerExitSnapshot");
    for required in [
        "suspending: Vec<Pid>",
        "suspending_remote: Vec<Pid>",
        "dist_busy_ports: Vec<DreamPort>",
        "fiber_apply_runner: Option<Pid>",
    ] {
        assert!(snapshot.contains(required), "missing snapshot: {required}");
    }

    let prepared = declaration_body(&table, "pub struct PreparedSelectedOwnerExit");
    for required in [
        "dist_relationship_noprocs: PreparedOwnedBatch",
        "dist_link_exit_batch: PreparedOwnedBatch",
        "dist_demonitors: PreparedOwnedBatch",
        "suspend_releases: Vec<SelectedOwnerExitSuspendRelease>",
        "fiber_apply_cancel: PreparedOwnedBatch<Pid>",
        "dist_wire_identity: Option<VmWireIdentity>",
    ] {
        assert!(
            prepared.contains(required),
            "missing prepared effect: {required}"
        );
    }

    let cleanup = declaration_body(&table, "fn cleanup_prepared_selected_owner_exit_metadata(");
    for forbidden in [
        "collect::<Vec",
        "release_suspends_by(",
        "release_remote_suspends_by(",
        "release_dist_parks_of(",
        "queue_fiber_apply_cancel(",
    ] {
        assert!(
            !cleanup.contains(forbidden),
            "post-close cleanup regained an allocating path: {forbidden}"
        );
    }
    assert!(cleanup.contains("try_push_prepared"));
}

#[test]
fn distribution_batches_are_fifo_and_incarnation_stamped() {
    let table = source("table.rs");
    for required in [
        "pending_dist_demonitors: OwnedBatchQueue<PendingDistDemonitor>",
        "pending_dist_link_exits: OwnedBatchQueue<PendingDistLinkExit>",
        "pending_dist_relationship_noprocs: OwnedBatchQueue<PendingDistRelationshipNoproc>",
        "commit_selected_owner_exit_dist_relationship_noprocs",
        "commit_selected_owner_exit_dist_link_exits",
        "commit_selected_owner_exit_dist_demonitors",
        "active_wire_identity()",
        "== Ok(prepared)",
    ] {
        assert!(
            table.contains(required),
            "missing dist batch law: {required}"
        );
    }
}

#[test]
fn selected_owner_exit_rejects_inactive_moving_precursor() {
    let table = source("table.rs");
    let route = declaration_body(&table, "fn prepared_signal_home(");
    let moving_at = route
        .find("ResolvedPidRouteState::Moving")
        .expect("selected route checks Moving first");
    let placement_at = route
        .find("self.placement_home")
        .expect("settled route may consult placement");
    assert!(moving_at < placement_at);

    let production = table
        .split_once("#[cfg(all(test, not(feature = \"term-heap-kernel-migration\")))]")
        .expect("table production precedes the default-only test module")
        .0;
    assert!(
        !production.contains(".begin_migration("),
        "the inactive migration precursor gained a production caller"
    );

    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    for entry in fs::read_dir(src).expect("process source directory") {
        let entry = entry.expect("process source entry");
        let path = entry.path();
        if path.extension().and_then(|extension| extension.to_str()) != Some("rs") {
            continue;
        }
        let source = fs::read_to_string(&path).expect("read process source file");
        let file_name = path.file_name().and_then(|name| name.to_str());
        let production = if file_name == Some("table.rs") {
            source
                .split_once("#[cfg(all(test, not(feature = \"term-heap-kernel-migration\")))]")
                .expect("table production precedes its terminal test module")
                .0
        } else {
            source.split("\nmod tests {").next().unwrap_or(&source)
        };
        assert!(
            !production.contains(".begin_migration(")
                && !production.contains("PidDirectory::begin_migration("),
            "the inactive precursor gained a caller in {}",
            path.display()
        );
        if matches!(file_name, Some("pid_directory.rs" | "live_set.rs")) {
            assert_eq!(
                production.matches(".begin_route_migration(").count(),
                1,
                "the private movement chain changed in {}",
                path.display()
            );
        } else {
            assert!(
                !production.contains("begin_route_migration("),
                "route movement bypasses the private precursor in {}",
                path.display()
            );
        }
    }
}
