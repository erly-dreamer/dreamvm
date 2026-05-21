//! Real-fixture tests for rizer-crashdump-diff.
//!
//! Loads pairs from the committed rizer-crashdump fixture set, calls `diff`,
//! and asserts on the committed `tests/fixtures/diff_expected.toml` digest.
//! This catches regressions in diff logic when either the crate code or the
//! fixture dumps change.
//!
//! Regenerate the digest via:
//!   cargo test --test gen_digest -- generate --nocapture --ignored

use rizer_crashdump::from_bytes;
use rizer_crashdump_diff::{EtsChange, ModuleChange, StackChange, diff};
use serde::Deserialize;
use std::collections::HashMap;

fn read_fixture(name: &str) -> Vec<u8> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("rizer-crashdump/tests/fixtures")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("failed to read fixture {:?}: {e}", path))
}

fn read_expected_toml() -> HashMap<String, PairDigest> {
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/diff_expected.toml");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read diff_expected.toml: {e}"));
    toml::from_str(&text).unwrap_or_else(|e| panic!("failed to parse diff_expected.toml: {e}"))
}

#[derive(Debug, Deserialize)]
struct PairDigest {
    memory_count: usize,
    process_count_delta: i64,
    heap_deltas: usize,
    modules_added: usize,
    modules_removed: usize,
    modules_version_changed: usize,
    modules_hot_code_load: usize,
    spawned_as_count: usize,
    ets_added: usize,
    ets_removed: usize,
    ets_grew: usize,
    ets_shrunk: usize,
    slogan_changed: bool,
    system_version_changed: bool,
    schedulers_changed: usize,
    dirty_run_queues_changed: usize,
    allocators_changed: usize,
    allocators_added: usize,
    allocators_removed: usize,
    atoms_added: usize,
    atoms_removed: usize,
    stacks_changed: usize,
    stacks_added: usize,
    stacks_removed: usize,
}

fn run_pair_test(name_a: &str, name_b: &str, key: &str, expected: &PairDigest) {
    let bytes_a = read_fixture(name_a);
    let bytes_b = read_fixture(name_b);
    let cd_a = from_bytes(&bytes_a).unwrap_or_else(|e| panic!("parse {name_a}: {e}"));
    let cd_b = from_bytes(&bytes_b).unwrap_or_else(|e| panic!("parse {name_b}: {e}"));
    let d = diff(&cd_a, &cd_b);

    let modules_added = d
        .modules
        .iter()
        .filter(|m| matches!(m.change, ModuleChange::Added { .. }))
        .count();
    let modules_removed = d
        .modules
        .iter()
        .filter(|m| matches!(m.change, ModuleChange::Removed { .. }))
        .count();
    let modules_version_changed = d
        .modules
        .iter()
        .filter(|m| matches!(m.change, ModuleChange::VersionChanged { .. }))
        .count();
    let modules_hot_code_load = d
        .modules
        .iter()
        .filter(|m| matches!(m.change, ModuleChange::HotCodeLoad { .. }))
        .count();
    let ets_added = d
        .ets_tables
        .iter()
        .filter(|t| matches!(t.change, EtsChange::Added { .. }))
        .count();
    let ets_removed = d
        .ets_tables
        .iter()
        .filter(|t| matches!(t.change, EtsChange::Removed { .. }))
        .count();
    let ets_grew = d
        .ets_tables
        .iter()
        .filter(|t| matches!(t.change, EtsChange::Grew { .. }))
        .count();
    let ets_shrunk = d
        .ets_tables
        .iter()
        .filter(|t| matches!(t.change, EtsChange::Shrunk { .. }))
        .count();
    let stacks_changed = d
        .stack_trace_deltas
        .iter()
        .filter(|s| matches!(s.change, StackChange::Diverged { .. }))
        .count();
    let stacks_added = d
        .stack_trace_deltas
        .iter()
        .filter(|s| matches!(s.change, StackChange::ProcessAdded { .. }))
        .count();
    let stacks_removed = d
        .stack_trace_deltas
        .iter()
        .filter(|s| matches!(s.change, StackChange::ProcessRemoved { .. }))
        .count();

    assert_eq!(
        d.memory.len(),
        expected.memory_count,
        "{key}: memory_count mismatch"
    );
    assert_eq!(
        d.process_count_delta, expected.process_count_delta,
        "{key}: process_count_delta mismatch"
    );
    assert_eq!(
        d.heap_deltas.len(),
        expected.heap_deltas,
        "{key}: heap_deltas count mismatch"
    );
    assert_eq!(
        modules_added, expected.modules_added,
        "{key}: modules_added mismatch"
    );
    assert_eq!(
        modules_removed, expected.modules_removed,
        "{key}: modules_removed mismatch"
    );
    assert_eq!(
        modules_version_changed, expected.modules_version_changed,
        "{key}: modules_version_changed mismatch"
    );
    assert_eq!(
        modules_hot_code_load, expected.modules_hot_code_load,
        "{key}: modules_hot_code_load mismatch"
    );
    assert_eq!(
        d.spawned_as.len(),
        expected.spawned_as_count,
        "{key}: spawned_as_count mismatch"
    );
    assert_eq!(ets_added, expected.ets_added, "{key}: ets_added mismatch");
    assert_eq!(
        ets_removed, expected.ets_removed,
        "{key}: ets_removed mismatch"
    );
    assert_eq!(ets_grew, expected.ets_grew, "{key}: ets_grew mismatch");
    assert_eq!(
        ets_shrunk, expected.ets_shrunk,
        "{key}: ets_shrunk mismatch"
    );
    assert_eq!(
        d.header.slogan_changed, expected.slogan_changed,
        "{key}: slogan_changed mismatch"
    );
    assert_eq!(
        d.header.system_version_changed, expected.system_version_changed,
        "{key}: system_version_changed mismatch"
    );
    assert_eq!(
        d.scheduler_deltas.len(),
        expected.schedulers_changed,
        "{key}: schedulers_changed mismatch"
    );
    assert_eq!(
        d.dirty_run_queue_deltas.len(),
        expected.dirty_run_queues_changed,
        "{key}: dirty_run_queues_changed mismatch"
    );
    assert_eq!(
        d.allocator_deltas.len(),
        expected.allocators_changed,
        "{key}: allocators_changed mismatch"
    );
    assert_eq!(
        d.allocators_added.len(),
        expected.allocators_added,
        "{key}: allocators_added mismatch"
    );
    assert_eq!(
        d.allocators_removed.len(),
        expected.allocators_removed,
        "{key}: allocators_removed mismatch"
    );
    assert_eq!(
        d.atom_table_delta.added.len(),
        expected.atoms_added,
        "{key}: atoms_added mismatch"
    );
    assert_eq!(
        d.atom_table_delta.removed.len(),
        expected.atoms_removed,
        "{key}: atoms_removed mismatch"
    );
    assert_eq!(
        stacks_changed, expected.stacks_changed,
        "{key}: stacks_changed mismatch"
    );
    assert_eq!(
        stacks_added, expected.stacks_added,
        "{key}: stacks_added mismatch"
    );
    assert_eq!(
        stacks_removed, expected.stacks_removed,
        "{key}: stacks_removed mismatch"
    );
}

// ---------------------------------------------------------------------------
// Self-diff identity tests (3 fixtures x 3 = 9 total; three are identity)
// ---------------------------------------------------------------------------

#[test]
fn minimal_self_diff_is_empty() {
    let expected = read_expected_toml();
    run_pair_test(
        "minimal.dump",
        "minimal.dump",
        "minimal_self",
        expected
            .get("minimal_self")
            .expect("diff_expected.toml should have [minimal_self]"),
    );
}

#[test]
fn with_distribution_self_diff_is_empty() {
    let expected = read_expected_toml();
    run_pair_test(
        "with-distribution.dump",
        "with-distribution.dump",
        "with_distribution_self",
        expected
            .get("with_distribution_self")
            .expect("diff_expected.toml should have [with_distribution_self]"),
    );
}

#[test]
fn with_many_processes_self_diff_is_empty() {
    let expected = read_expected_toml();
    run_pair_test(
        "with-many-processes.dump",
        "with-many-processes.dump",
        "with_many_processes_self",
        expected
            .get("with_many_processes_self")
            .expect("diff_expected.toml should have [with_many_processes_self]"),
    );
}

// ---------------------------------------------------------------------------
// Cross-fixture diffs
// ---------------------------------------------------------------------------

#[test]
fn minimal_vs_with_distribution() {
    let expected = read_expected_toml();
    run_pair_test(
        "minimal.dump",
        "with-distribution.dump",
        "minimal_vs_with_distribution",
        expected
            .get("minimal_vs_with_distribution")
            .expect("diff_expected.toml should have [minimal_vs_with_distribution]"),
    );
}

#[test]
fn minimal_vs_with_many_processes() {
    let expected = read_expected_toml();
    run_pair_test(
        "minimal.dump",
        "with-many-processes.dump",
        "minimal_vs_with_many_processes",
        expected
            .get("minimal_vs_with_many_processes")
            .expect("diff_expected.toml should have [minimal_vs_with_many_processes]"),
    );
}

#[test]
fn with_distribution_vs_with_many_processes() {
    let expected = read_expected_toml();
    run_pair_test(
        "with-distribution.dump",
        "with-many-processes.dump",
        "with_distribution_vs_with_many_processes",
        expected
            .get("with_distribution_vs_with_many_processes")
            .expect("diff_expected.toml should have [with_distribution_vs_with_many_processes]"),
    );
}
