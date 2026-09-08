//! Structural laws for selected pending-BEAM activation.

use std::fs;
use std::path::{Path, PathBuf};

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("dreamvm-sched remains below <workspace>/crates")
        .to_path_buf()
}

fn source(path: &str) -> String {
    fs::read_to_string(workspace_root().join(path)).expect("guard source must be readable")
}

fn rust_item<'source>(source: &'source str, marker: &str) -> &'source str {
    let start = source
        .find(marker)
        .unwrap_or_else(|| panic!("missing Rust item: {marker}"));
    let body_start = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .unwrap_or_else(|| panic!("missing Rust item body: {marker}"));
    let mut depth = 0usize;
    for (offset, byte) in source[body_start..].bytes().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return &source[start..=body_start + offset];
                }
            }
            _ => {}
        }
    }
    panic!("unterminated Rust item: {marker}")
}

#[test]
fn selected_drain_prepares_publication_before_withdrawing_the_intent() {
    let drain = source("crates/dreamvm-sched/src/run_loop/drain.rs");
    let selected = rust_item(&drain, "fn drain_spawn_intents(&mut self)");
    let directory = selected
        .find("prepare_pending_spawn_activation")
        .expect("directory publication is prepared fallibly");
    let placement = selected
        .find("prepare_fresh_set")
        .expect("cross-scheduler placement is prepared fallibly");
    let activate = selected
        .find("activate_selected_pending_beam")
        .expect("selected activation owns the stopped transaction");
    assert!(directory < activate);
    assert!(placement < activate);
    assert!(selected[activate..].contains("directory_activation.publish()"));
    assert!(selected[activate..].contains("placement.publish()"));
    for forbidden in ["intent.clone()", "OffHeapTerm", "ProcessHome"] {
        assert!(
            !selected.contains(forbidden),
            "selected activation retained forbidden surface {forbidden}"
        );
    }
}

#[test]
fn activation_import_is_complete_rooted_and_retry_restores_the_owner() {
    let kernel = source("crates/dreamvm-sched/src/process_kernel.rs");
    let activate = rust_item(&kernel, "pub(crate) fn activate_selected_pending_beam(");
    for required in [
        "claim_pending_beam_intent",
        "RootCountPlan::taskless",
        "RootScope::split_taskless",
        "RunningRootInventory::new",
        "prepare_guarded_owned_term_term_build",
        "install_recoverable",
        "claim.restore_intent",
    ] {
        assert!(
            activate.contains(required),
            "missing activation law {required}"
        );
    }
    let install = activate
        .find("install_recoverable")
        .expect("owned arguments install into the unpublished child");
    let publish = activate
        .find("publish_external(&lease.process().status)")
        .expect("external publication is an infallible tail");
    assert!(install < publish);
}

#[test]
fn claim_drop_and_autoload_defer_preserve_exact_fifo_ownership() {
    let store = source("crates/dreamvm-sched/src/resident_store.rs");
    let claim_drop = rust_item(&store, "impl Drop for PendingBeamIntentClaim<'_, '_>");
    assert!(claim_drop.contains("restore_pending_front"));
    assert!(claim_drop.contains("ResidentExecution::PendingSpawn"));
    let restore = rust_item(&store, "fn restore_pending_front(");
    assert!(restore.contains("restore_prepared_front"));

    let defer = rust_item(&store, "pub(crate) fn defer_pending_beam_intent_front(");
    assert!(defer.contains("take_pending_current(PendingResidentKind::Spawn)"));
    assert!(defer.contains("lease.restore_origin()"));
}

#[test]
fn pinned_real_fixture_spawns_a_child_and_consumes_live_data_after_gc() {
    let fixture = source("crates/dreamvm-test-fixtures/sources/system_monitor_large_heap.erl");
    for required in [
        "spawn(fun() ->",
        "Live = build_terms(40000)",
        "erlang:garbage_collect()",
        "Sum = sum_tags(Live)",
        "Self ! {child_done, Sum}",
    ] {
        assert!(fixture.contains(required), "fixture lost {required}");
    }

    let test = source("crates/dreamvm-sched/tests/system_monitor_hooks.rs");
    let runtime = rust_item(&test, "fn system_monitor_large_heap_fires()");
    assert!(runtime.contains("run_fixture(\"system_monitor_large_heap\")"));
    assert!(runtime.contains("assert_pass"));
}
