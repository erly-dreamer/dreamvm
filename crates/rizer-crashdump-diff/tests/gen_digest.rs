//! Digest generator for rizer-crashdump-diff fixture regression tests.
//!
//! Run via `cargo xtask gen-crashdump-diff-fixtures` to regenerate
//! `tests/fixtures/diff_expected.toml`. The xtask command shells out
//! to `cargo test --test gen_digest -- generate --ignored`.
//!
//! This test is marked `#[ignore]` so it does not run in CI; invoke
//! explicitly to regenerate the committed digest.

use rizer_crashdump::from_bytes;
use rizer_crashdump_diff::{StackChange, diff};

fn read_fixture(name: &str) -> Vec<u8> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("rizer-crashdump/tests/fixtures")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("failed to read fixture {:?}: {e}", path))
}

fn write_expected_toml(contents: &str) {
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/diff_expected.toml");
    std::fs::write(&path, contents)
        .unwrap_or_else(|e| panic!("failed to write diff_expected.toml: {e}"));
    eprintln!("Wrote {}", path.display());
}

#[derive(Debug)]
struct PairDigest {
    pair: String,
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

impl PairDigest {
    fn to_toml_section(&self) -> String {
        format!(
            "[{}]\n\
             memory_count = {}\n\
             process_count_delta = {}\n\
             heap_deltas = {}\n\
             modules_added = {}\n\
             modules_removed = {}\n\
             modules_version_changed = {}\n\
             modules_hot_code_load = {}\n\
             spawned_as_count = {}\n\
             ets_added = {}\n\
             ets_removed = {}\n\
             ets_grew = {}\n\
             ets_shrunk = {}\n\
             slogan_changed = {}\n\
             system_version_changed = {}\n\
             schedulers_changed = {}\n\
             dirty_run_queues_changed = {}\n\
             allocators_changed = {}\n\
             allocators_added = {}\n\
             allocators_removed = {}\n\
             atoms_added = {}\n\
             atoms_removed = {}\n\
             stacks_changed = {}\n\
             stacks_added = {}\n\
             stacks_removed = {}\n",
            self.pair,
            self.memory_count,
            self.process_count_delta,
            self.heap_deltas,
            self.modules_added,
            self.modules_removed,
            self.modules_version_changed,
            self.modules_hot_code_load,
            self.spawned_as_count,
            self.ets_added,
            self.ets_removed,
            self.ets_grew,
            self.ets_shrunk,
            self.slogan_changed,
            self.system_version_changed,
            self.schedulers_changed,
            self.dirty_run_queues_changed,
            self.allocators_changed,
            self.allocators_added,
            self.allocators_removed,
            self.atoms_added,
            self.atoms_removed,
            self.stacks_changed,
            self.stacks_added,
            self.stacks_removed,
        )
    }
}

fn compute_digest(name_a: &str, name_b: &str, pair_key: &str) -> PairDigest {
    let bytes_a = read_fixture(name_a);
    let bytes_b = read_fixture(name_b);
    let cd_a = from_bytes(&bytes_a).unwrap_or_else(|e| panic!("parse {name_a}: {e}"));
    let cd_b = from_bytes(&bytes_b).unwrap_or_else(|e| panic!("parse {name_b}: {e}"));
    let d = diff(&cd_a, &cd_b);

    let modules_added = d
        .modules
        .iter()
        .filter(|m| matches!(m.change, rizer_crashdump_diff::ModuleChange::Added { .. }))
        .count();
    let modules_removed = d
        .modules
        .iter()
        .filter(|m| matches!(m.change, rizer_crashdump_diff::ModuleChange::Removed { .. }))
        .count();
    let modules_version_changed = d
        .modules
        .iter()
        .filter(|m| {
            matches!(
                m.change,
                rizer_crashdump_diff::ModuleChange::VersionChanged { .. }
            )
        })
        .count();
    let modules_hot_code_load = d
        .modules
        .iter()
        .filter(|m| {
            matches!(
                m.change,
                rizer_crashdump_diff::ModuleChange::HotCodeLoad { .. }
            )
        })
        .count();

    let ets_added = d
        .ets_tables
        .iter()
        .filter(|t| matches!(t.change, rizer_crashdump_diff::EtsChange::Added { .. }))
        .count();
    let ets_removed = d
        .ets_tables
        .iter()
        .filter(|t| matches!(t.change, rizer_crashdump_diff::EtsChange::Removed { .. }))
        .count();
    let ets_grew = d
        .ets_tables
        .iter()
        .filter(|t| matches!(t.change, rizer_crashdump_diff::EtsChange::Grew { .. }))
        .count();
    let ets_shrunk = d
        .ets_tables
        .iter()
        .filter(|t| matches!(t.change, rizer_crashdump_diff::EtsChange::Shrunk { .. }))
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

    PairDigest {
        pair: pair_key.to_string(),
        memory_count: d.memory.len(),
        process_count_delta: d.process_count_delta,
        heap_deltas: d.heap_deltas.len(),
        modules_added,
        modules_removed,
        modules_version_changed,
        modules_hot_code_load,
        spawned_as_count: d.spawned_as.len(),
        ets_added,
        ets_removed,
        ets_grew,
        ets_shrunk,
        slogan_changed: d.header.slogan_changed,
        system_version_changed: d.header.system_version_changed,
        schedulers_changed: d.scheduler_deltas.len(),
        dirty_run_queues_changed: d.dirty_run_queue_deltas.len(),
        allocators_changed: d.allocator_deltas.len(),
        allocators_added: d.allocators_added.len(),
        allocators_removed: d.allocators_removed.len(),
        atoms_added: d.atom_table_delta.added.len(),
        atoms_removed: d.atom_table_delta.removed.len(),
        stacks_changed,
        stacks_added,
        stacks_removed,
    }
}

#[test]
#[ignore]
fn generate() {
    let pairs: &[(&str, &str, &str)] = &[
        ("minimal.dump", "minimal.dump", "minimal_self"),
        (
            "with-distribution.dump",
            "with-distribution.dump",
            "with_distribution_self",
        ),
        (
            "with-many-processes.dump",
            "with-many-processes.dump",
            "with_many_processes_self",
        ),
        (
            "minimal.dump",
            "with-distribution.dump",
            "minimal_vs_with_distribution",
        ),
        (
            "minimal.dump",
            "with-many-processes.dump",
            "minimal_vs_with_many_processes",
        ),
        (
            "with-distribution.dump",
            "with-many-processes.dump",
            "with_distribution_vs_with_many_processes",
        ),
    ];

    let sections: Vec<String> = pairs
        .iter()
        .map(|(a, b, key)| compute_digest(a, b, key).to_toml_section())
        .collect();

    let header = "# diff_expected.toml -- per-pair count digest for regression catching.\n\
                  # Regenerate via: cargo test --test gen_digest -- generate --nocapture --ignored\n\n";
    let toml = format!("{}{}", header, sections.join("\n"));
    write_expected_toml(&toml);
}
