//! Source laws for selected portable-hash continuation ownership.

#![cfg(feature = "term-heap-kernel-migration")]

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
        .expect("dreamvm-bif-erlang remains below <workspace>/crates")
        .to_path_buf()
}

fn item<'source>(source: &'source str, marker: &str) -> &'source str {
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
                depth -= 1;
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
fn selected_exports_use_one_bounded_yielding_hash_authority() {
    let source = read(workspace_root().join("crates/dreamvm-bif-erlang/src/phash2.rs"));
    for (function, result) in [
        ("bif_phash2_1_selected", "Hash2Default"),
        ("bif_phash2_2_selected", "Hash2Range"),
        ("bif_phash_2_selected", "LegacyRange"),
    ] {
        let route = item(&source, &format!("pub fn {function}"));
        assert!(route.contains("NativeOutcome::YieldingBifStart"));
        assert!(route.contains(result));
        assert!(!route.contains("Term"));
    }
    let resume = item(
        &source,
        "impl YieldingBifContinuation for PortableHashContinuation",
    );
    assert!(resume.contains("context.advance_portable_hash("));
    assert!(resume.contains("YieldingPortableHashStep::Pending"));
    assert!(resume.contains("YieldingPortableHashStep::Ready"));
    assert!(resume.contains("context.raise_badarg()?"));
    assert!(!resume.contains("take_owned_roots"));
}

#[test]
fn holder_transfers_and_inventories_the_exact_source_once() {
    let root = workspace_root();
    let interp = read(root.join("crates/dreamvm-interp/src/lib.rs"));
    let start = item(
        &interp,
        "pub fn start_or_resume_resident_yielding_portable_hash(",
    );
    assert!(start.contains("wrapper.roots.take(source)?"));
    assert!(start.contains("wrapper.roots.restore_taken(source, source_word)?"));
    assert!(start.contains("refresh_portable_hash_session_after_collection"));
    assert!(start.contains("advance_portable_hash_session"));
    let visitor = item(&interp, "fn visit_roots_mut<'roots>(");
    let holder_visitor = &interp[interp
        .find("impl ResidentYieldingBif")
        .expect("yielding holder remains present")..];
    let holder_visitor = item(holder_visitor, "fn visit_roots_mut<'roots>(");
    assert!(holder_visitor.contains("session.visit_roots_mut(visit)"));
    assert!(interp.contains("RegionSetPortableHashSession::root_count"));
    assert!(visitor.contains("for slot in &mut self.slots"));
}

#[test]
fn scheduler_retries_needs_and_retires_every_terminal() {
    let root = workspace_root();
    let kernel = read(root.join("crates/dreamvm-sched/src/process_kernel.rs"));
    let advance = item(&kernel, "fn advance_portable_hash(");
    for required in [
        "Progress::NeedCapacity",
        "reserve_resident_yielding_portable_hash",
        "placeholder_prepared: false",
        "placeholder_prepared: true",
        "with_running_root_inventory(",
        "fulfill_yielding_portable_hash_root(",
        "cancel_resident_yielding_portable_hash_root(",
        "Progress::Ready",
        "finish_resident_yielding_portable_hash()?",
    ] {
        assert!(advance.contains(required), "missing hash step: {required}");
    }
    let inventory = read(root.join("crates/dreamvm-sched/src/root_inventory.rs"));
    let fulfill = item(&inventory, "fn fulfill_yielding_portable_hash_root(");
    assert!(fulfill.contains("RootCategory::YieldingBif"));
    assert!(fulfill.contains("source_category_ordinal()"));
    assert!(fulfill.contains("target_category_ordinal()"));
}

#[test]
fn live_selected_path_has_no_detach_or_materialization_fallback() {
    let root = workspace_root();
    let paths = [
        "crates/dreamvm-bif-erlang/src/phash2.rs",
        "crates/dreamvm-error/src/lib.rs",
        "crates/dreamvm-interp/src/lib.rs",
        "crates/dreamvm-process/src/resident_ops.rs",
        "crates/dreamvm-gc/src/heap.rs",
        "crates/dreamvm-sched/src/process_kernel.rs",
    ];
    let needles = [
        "take_owned_roots",
        "detach_owned_term",
        "start_fragment_root_batch_detach",
        "finish_fragment_root_batch_detach",
        "materialize_owned_term",
    ];
    for path in paths {
        let source = read(root.join(path));
        let relevant = source
            .lines()
            .filter(|line| {
                line.contains("portable_hash")
                    || line.contains("PortableHash")
                    || line.contains("phash2")
            })
            .collect::<Vec<_>>()
            .join("\n");
        for needle in needles {
            assert!(
                !relevant.contains(needle),
                "portable hash in {path} must not use {needle}"
            );
        }
    }
}
