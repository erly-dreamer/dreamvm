//! Source guard for deferred selected owner-exit reason replacement.

#[path = "support/module_source.rs"]
mod module_source;

#[path = "support/rust_source.rs"]
mod rust_source;

fn source(name: &str) -> String {
    module_source::module_source(name)
}

#[test]
fn mixed_trace_roles_use_only_the_guarded_batch_import() {
    let inbox = source("inbox.rs");
    for required in [
        "enum ResidentSignalOwnedRoots",
        "Cohort(OwnedTermCohort)",
        "ExitReasonAndTrace { reason: OwnedTerm, label: OwnedTerm }",
        "prepare_guarded_owned_term_import_batch_install(",
        "install_import_batch()",
        "ResidentInboxPublicationRetry::Inventory(failure)",
        "ResidentInboxPublicationRetry::RootScratchAllocation",
    ] {
        assert!(
            inbox.contains(required),
            "missing mixed-root law: {required}"
        );
    }
}

#[test]
fn containment_releases_metadata_and_publishes_peer_retirement() {
    let table = source("table.rs");
    let cleanup = rust_source::item(&table, "fn cleanup_prepared_selected_owner_exit_metadata(");
    for required in [
        "owner.commit_prepared_fiber_apply_cancels(fiber_apply_cancel)",
        "inbound_dist_name_monitors",
        "cancel_pending_dist_monitor(pid, &target, reference)",
        "commit_selected_owner_exit_suspend_release(owner, pid, release)",
        "state.dist_port_suspends.get_mut(&port)",
        "rare.suspending.remove(pid)",
    ] {
        assert!(
            cleanup.contains(required),
            "missing cleanup law: {required}"
        );
    }

    // Local monitor targets may live on another scheduler, so their incoming
    // half is retired by a published demonitor, never a direct resident write.
    assert!(!cleanup.contains("remove_incoming_monitor"));
    assert!(table.contains("each local origin monitor retains one prepared route"));

    let commit = rust_source::item(&table, "pub fn commit_selected_owner_exit(");
    let contain = rust_source::item(&table, "pub fn contain_prepared_selected_owner_exit(");
    assert!(commit.contains("cleanup_prepared_selected_owner_exit_metadata("));
    assert!(commit.contains("catch_unwind"));
    assert!(commit.contains("commit_prepared_selected_owner_exit_publication"));
    assert!(commit.contains("commit_selected_owner_exit_dist_link_exits"));
    assert!(commit.contains("commit_selected_owner_exit_dist_demonitors"));
    assert!(contain.contains("drop(prepared.lifecycle.take())"));
    assert!(contain.contains("take_startup_close_reason()"));
    assert!(contain.contains("take_rust_host_callback_reason()"));
    assert!(contain.contains("take_rust_host_attachment_reason()"));
    assert!(contain.contains("commit_selected_owner_exit(owner, prepared)"));
}
