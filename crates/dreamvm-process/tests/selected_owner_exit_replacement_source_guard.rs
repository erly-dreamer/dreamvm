//! Source guard for deferred selected owner-exit reason replacement.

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
    let roots = declaration_body(&inbox, "enum ResidentSignalOwnedRoots");
    for forbidden in ["Term::", "OffHeapTerm", "term_clone(", "into_raw("] {
        assert!(
            !roots.contains(forbidden),
            "mixed-root publication regained a legacy bridge: {forbidden}"
        );
    }
}

#[test]
fn deferred_replacement_excludes_fixed_and_consumed_roles() {
    let table = source("table.rs");
    for required in [
        "FixedRecipe(",
        "OwnerReasonRecipe(",
        "PreparedResidentSignalBatch",
        "pub fn replace_deferred_reason(",
        "self.startup_close_reason.is_none()",
        "self.rust_host_callback_reason.is_none()",
        "self.rust_host_attachment_reason.is_none()",
        "fanout_replacement_owner_exit_reason(replacement, &arities)",
        "SelectedOwnerExitPublication::OwnerReasonRecipe(_, recipe)",
    ] {
        assert!(
            table.contains(required),
            "missing replacement law: {required}"
        );
    }
    let start = table
        .find("pub fn replace_deferred_reason(")
        .expect("replacement terminal");
    let end = table[start..]
        .find("/// Take the exact startup close reason")
        .map(|offset| start + offset)
        .expect("replacement terminal end");
    let body = &table[start..end];
    assert!(!body.contains("FixedRecipe(_, recipe)"));
    assert!(!body.contains("advance_seq_trace"));
    assert!(!body.contains("term_clone("));
    assert!(!body.contains("OffHeapTerm"));
}

#[test]
fn containment_releases_metadata_and_publishes_peer_retirement() {
    let table = source("table.rs");
    let cleanup = declaration_body(&table, "fn cleanup_prepared_selected_owner_exit_metadata(");
    for required in [
        "owner.commit_prepared_fiber_apply_cancels(fiber_apply_cancel)",
        "inbound_dist_name_monitors",
        "process.remove_incoming_monitor(reference)",
        "owner.take_monitor_tag(pid, reference)",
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

    let commit = declaration_body(&table, "pub fn commit_selected_owner_exit(");
    let contain = declaration_body(&table, "pub fn contain_prepared_selected_owner_exit(");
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
