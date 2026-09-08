//! Selected Jiffy ownership and activation source guard.

use std::fs;
use std::path::{Path, PathBuf};

fn read(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path).expect("source guard reads tracked UTF-8 source")
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("Jiffy crate belongs to the workspace")
        .to_path_buf()
}

#[test]
fn selected_jiffy_admits_all_four_mfas_through_one_root_only_protocol() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let selected = read(manifest.join("src/selected.rs"));
    let production = selected
        .split("#[cfg(test)]")
        .next()
        .expect("selected production remains delimited from its mock destination");
    for entry in [
        "pub fn bif_encode_selected<'call>(",
        "pub fn bif_encode2_selected<'call>(",
        "pub fn bif_decode_selected<'call>(",
        "pub fn bif_decode2_selected<'call>(",
    ] {
        assert!(
            production.contains(entry),
            "missing selected Jiffy entry: {entry}"
        );
    }
    assert_eq!(
        production
            .matches("NativeOutcome::YieldingBifStart(")
            .count(),
        4
    );
    for retained in [
        "YieldingRootId",
        "YieldingMapSnapshotId",
        "context.number(",
        "context.open_map_snapshot(",
        "context.replace_root_with_canonical_map(",
        "context.raise_error(",
    ] {
        assert!(
            production.contains(retained),
            "missing selected ownership law: {retained}"
        );
    }
    assert!(selected.contains("fn selected_jiffy_entries_are_registered_exactly_once()"));
    for forbidden in [
        "use dreamvm_term::Term",
        "OffHeapTerm",
        "OwnedTerm",
        "PreparedTermBuildPlan",
        "unsafe {",
    ] {
        assert!(
            !production.contains(forbidden),
            "selected Jiffy must not retain or recover a raw term authority: {forbidden}"
        );
    }
}

#[test]
fn selected_jiffy_owns_retry_drop_and_late_terminal_conservation() {
    let root = workspace_root();
    let selected = read(root.join("crates/dreamvm-bif-jiffy/src/selected.rs"));
    let interpreter = read(root.join("crates/dreamvm-interp/src/lib.rs"));
    let kernel = read(root.join("crates/dreamvm-sched/src/process_kernel.rs"));
    for law in [
        "try_clone_bytes",
        "self.materialize.push(task);",
        "context.release_root(target)",
        "dropping_between_slices_publishes_nothing_and_leaves_process_roots_owned",
    ] {
        assert!(
            selected.contains(law),
            "missing selected Jiffy retry/drop law: {law}"
        );
    }
    for law in [
        "struct ResidentYieldingRootSlab",
        "struct ResidentYieldingMapSnapshotSlab",
        "fn process_exit_between_slices_drops_host_state_with_the_exact_root_wrapper()",
        "fn consume_resident_yielding_canonical_map_roots(",
    ] {
        assert!(
            interpreter.contains(law),
            "missing resident ownership law: {law}"
        );
    }
    for law in [
        "fn install_canonical_map(",
        "indices[write] = indices[last];",
        "resident_yielding_roots_total_cmp(",
        "consume_resident_yielding_canonical_map_roots(pairs)",
        "fn install_error_plan(",
    ] {
        assert!(
            kernel.contains(law),
            "missing destination transaction law: {law}"
        );
    }
}

#[test]
fn selected_map_encode_uses_the_ordered_source_free_snapshot() {
    let root = workspace_root();
    let selected = read(root.join("crates/dreamvm-bif-jiffy/src/selected.rs"));
    let interpreter = read(root.join("crates/dreamvm-interp/src/lib.rs"));
    let map_drain = selected
        .split("} => match context.advance_map_snapshot(snapshot, accumulator)? {")
        .nth(1)
        .and_then(|tail| tail.split("EncodeTask::Iodata").next())
        .expect("selected map drain remains a distinct encoder task");
    let dynamic_snapshot = interpreter
        .split("fn open(\n        &mut self,\n        map: dreamvm_error::YieldingRootId,")
        .nth(1)
        .and_then(|tail| tail.split("fn retire(").next())
        .expect("dynamic resident snapshot admission remains present");

    assert!(selected.contains("YieldingMapSnapshotDirection::Reverse"));
    assert!(selected.contains("YieldingMapSnapshotRole::Association"));
    assert!(map_drain.contains("YieldingMapSnapshotStep::Pending { reductions }"));
    assert!(map_drain.contains("self.tasks.push(EncodeTask::MapDrain"));
    assert!(map_drain.contains("YieldingBifStep::Yielded"));
    assert!(dynamic_snapshot.contains("PreparedResidentMapSnapshotOrder::ExactKey"));
    assert!(selected.contains("fn selected_map_encode_yields_for_source_free_snapshot_progress()"));
}

#[test]
fn selected_feature_replaces_the_legacy_registry_without_a_second_provider() {
    let root = workspace_root();
    let provider_manifest = read(root.join("crates/dreamvm-bif-jiffy/Cargo.toml"));
    let provider = read(root.join("crates/dreamvm-bif-jiffy/src/lib.rs"));
    let churn = read(root.join("crates/dreamvm-bif-jiffy/examples/jiffy_churn.rs"));
    let facade_manifest = read(root.join("crates/dreamvm/Cargo.toml"));
    let facade = read(root.join("crates/dreamvm/src/lib.rs"));
    assert!(provider_manifest.contains("term-heap-kernel-migration = ["));
    assert!(provider_manifest.contains(
        "dreamvm-test-harness = { path = \"../dreamvm-test-harness\", default-features = false }"
    ));
    assert!(facade_manifest.contains("dreamvm-bif-jiffy = { path = \"../dreamvm-bif-jiffy\" }"));
    assert!(facade_manifest.contains("\"dreamvm-bif-jiffy/term-heap-kernel-migration\""));
    assert!(provider.contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\npub static BIF_REGISTRY"
    ));
    assert!(churn.contains("#[cfg(feature = \"term-heap-kernel-migration\")]\nfn main() {}"));
    let legacy = facade
        .split("// --- jiffy:* ---")
        .nth(1)
        .and_then(|tail| tail.split("// --- dreamvm-logging").next())
        .expect("facade Jiffy legacy block remains delimited");
    assert!(legacy.contains("not(feature = \"term-heap-kernel-migration\")"));
}
