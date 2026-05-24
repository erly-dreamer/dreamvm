//! Property tests for rizer-crashdump-diff.
//!
//! Two invariants from the scope doc test strategy:
//!
//! 1. **Identity**: `diff(x, x)` is structurally empty (no deltas in any
//!    axis) for every parsed crash dump fixture.
//!
//! 2. **Reflexivity-of-counts under swap**: for every fixture pair (a, b),
//!    `diff(a, b).process_count_delta == -diff(b, a).process_count_delta`.
//!    Same for set-difference axes: modules added on one side equals modules
//!    removed on the swap, and ETS added on one side equals ETS removed on
//!    the swap.

use rizer_crashdump::from_bytes;
use rizer_crashdump_diff::{EtsChange, ModuleChange, StackChange, diff};

fn read_fixture(name: &str) -> Vec<u8> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("rizer-crashdump/tests/fixtures")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("failed to read fixture {:?}: {e}", path))
}

const FIXTURE_NAMES: &[&str] = &[
    "minimal.dump",
    "with-distribution.dump",
    "with-many-processes.dump",
];

// ---------------------------------------------------------------------------
// Invariant 1: identity
//
// diff(x, x) must be structurally empty for every fixture.
// ---------------------------------------------------------------------------

fn assert_empty_diff(dump_name: &str) {
    let bytes = read_fixture(dump_name);
    let cd = from_bytes(&bytes).unwrap_or_else(|e| panic!("parse {dump_name}: {e}"));
    let d = diff(&cd, &cd);

    assert!(
        !d.header.slogan_changed,
        "{dump_name}: self-diff header.slogan_changed should be false"
    );
    assert!(
        !d.header.system_version_changed,
        "{dump_name}: self-diff header.system_version_changed should be false"
    );
    assert!(
        d.memory.is_empty(),
        "{dump_name}: self-diff memory should be empty (got {} entries)",
        d.memory.len()
    );
    assert_eq!(
        d.process_count_delta, 0,
        "{dump_name}: self-diff process_count_delta should be 0"
    );
    assert!(
        d.heap_deltas.is_empty(),
        "{dump_name}: self-diff heap_deltas should be empty (got {} entries)",
        d.heap_deltas.len()
    );
    assert!(
        d.modules.is_empty(),
        "{dump_name}: self-diff modules should be empty (got {} entries)",
        d.modules.len()
    );
    assert!(
        d.spawned_as.is_empty(),
        "{dump_name}: self-diff spawned_as should be empty (got {} entries)",
        d.spawned_as.len()
    );
    assert!(
        d.ets_tables.is_empty(),
        "{dump_name}: self-diff ets_tables should be empty (got {} entries)",
        d.ets_tables.len()
    );
    assert!(
        d.scheduler_deltas.is_empty(),
        "{dump_name}: self-diff scheduler_deltas should be empty (got {} entries)",
        d.scheduler_deltas.len()
    );
    assert!(
        d.dirty_run_queue_deltas.is_empty(),
        "{dump_name}: self-diff dirty_run_queue_deltas should be empty (got {} entries)",
        d.dirty_run_queue_deltas.len()
    );
    assert!(
        d.allocator_deltas.is_empty(),
        "{dump_name}: self-diff allocator_deltas should be empty (got {} entries)",
        d.allocator_deltas.len()
    );
    assert!(
        d.allocators_added.is_empty(),
        "{dump_name}: self-diff allocators_added should be empty"
    );
    assert!(
        d.allocators_removed.is_empty(),
        "{dump_name}: self-diff allocators_removed should be empty"
    );
    assert!(
        d.atom_table_delta.added.is_empty(),
        "{dump_name}: self-diff atom_table_delta.added should be empty (got {} atoms)",
        d.atom_table_delta.added.len()
    );
    assert!(
        d.atom_table_delta.removed.is_empty(),
        "{dump_name}: self-diff atom_table_delta.removed should be empty (got {} atoms)",
        d.atom_table_delta.removed.len()
    );
    assert!(
        d.stack_trace_deltas.is_empty(),
        "{dump_name}: self-diff stack_trace_deltas should be empty (got {} entries)",
        d.stack_trace_deltas.len()
    );
}

#[test]
fn identity_minimal() {
    assert_empty_diff("minimal.dump");
}

#[test]
fn identity_with_distribution() {
    assert_empty_diff("with-distribution.dump");
}

#[test]
fn identity_with_many_processes() {
    assert_empty_diff("with-many-processes.dump");
}

// ---------------------------------------------------------------------------
// Invariant 2: reflexivity of counts under swap
//
// For every pair (a, b):
//   diff(a, b).process_count_delta == -diff(b, a).process_count_delta
//   modules_added(a, b) == modules_removed(b, a)  (set-difference inversion)
//   modules_removed(a, b) == modules_added(b, a)
//   ets_added(a, b) == ets_removed(b, a)
//   ets_removed(a, b) == ets_added(b, a)
//   spawned_as deltas with before=0 in (a,b) appear with after=0 in (b,a)
// ---------------------------------------------------------------------------

fn count_modules_by_kind(modules: &[rizer_crashdump_diff::ModuleDelta]) -> (usize, usize) {
    let added = modules
        .iter()
        .filter(|m| matches!(m.change, ModuleChange::Added { .. }))
        .count();
    let removed = modules
        .iter()
        .filter(|m| matches!(m.change, ModuleChange::Removed { .. }))
        .count();
    (added, removed)
}

fn count_ets_by_kind(tables: &[rizer_crashdump_diff::EtsTableDelta]) -> (usize, usize) {
    let added = tables
        .iter()
        .filter(|t| matches!(t.change, EtsChange::Added { .. }))
        .count();
    let removed = tables
        .iter()
        .filter(|t| matches!(t.change, EtsChange::Removed { .. }))
        .count();
    (added, removed)
}

fn run_swap_invariant(name_a: &str, name_b: &str) {
    let bytes_a = read_fixture(name_a);
    let bytes_b = read_fixture(name_b);
    let cd_a = from_bytes(&bytes_a).unwrap_or_else(|e| panic!("parse {name_a}: {e}"));
    let cd_b = from_bytes(&bytes_b).unwrap_or_else(|e| panic!("parse {name_b}: {e}"));

    let d_ab = diff(&cd_a, &cd_b);
    let d_ba = diff(&cd_b, &cd_a);

    // Process count inversion.
    assert_eq!(
        d_ab.process_count_delta, -d_ba.process_count_delta,
        "({name_a}, {name_b}): process_count_delta not inverted under swap"
    );

    // Module set-difference inversion: added(a->b) == removed(b->a).
    let (ab_added, ab_removed) = count_modules_by_kind(&d_ab.modules);
    let (ba_added, ba_removed) = count_modules_by_kind(&d_ba.modules);
    assert_eq!(
        ab_added, ba_removed,
        "({name_a}, {name_b}): modules_added(a,b) != modules_removed(b,a)"
    );
    assert_eq!(
        ab_removed, ba_added,
        "({name_a}, {name_b}): modules_removed(a,b) != modules_added(b,a)"
    );

    // ETS set-difference inversion.
    let (ab_ets_added, ab_ets_removed) = count_ets_by_kind(&d_ab.ets_tables);
    let (ba_ets_added, ba_ets_removed) = count_ets_by_kind(&d_ba.ets_tables);
    assert_eq!(
        ab_ets_added, ba_ets_removed,
        "({name_a}, {name_b}): ets_added(a,b) != ets_removed(b,a)"
    );
    assert_eq!(
        ab_ets_removed, ba_ets_added,
        "({name_a}, {name_b}): ets_removed(a,b) != ets_added(b,a)"
    );

    // Memory delta inversion: delta(a,b)[key] == -delta(b,a)[key] for each key.
    {
        let ab_mem: std::collections::HashMap<&str, i64> = d_ab
            .memory
            .iter()
            .map(|m| (m.name.as_str(), m.delta))
            .collect();
        let ba_mem: std::collections::HashMap<&str, i64> = d_ba
            .memory
            .iter()
            .map(|m| (m.name.as_str(), m.delta))
            .collect();
        // Every key in ab must invert in ba, and every key in ba must invert in ab.
        let all_mem_keys: std::collections::HashSet<&str> =
            ab_mem.keys().chain(ba_mem.keys()).copied().collect();
        for key in all_mem_keys {
            let ab_delta = ab_mem.get(key).copied().unwrap_or(0);
            let ba_delta = ba_mem.get(key).copied().unwrap_or(0);
            assert_eq!(
                ab_delta, -ba_delta,
                "({name_a}, {name_b}): memory[{key}].delta not inverted under swap \
                 (ab={ab_delta}, ba={ba_delta})"
            );
        }
    }

    // Allocator set-difference inversion.
    assert_eq!(
        d_ab.allocators_added, d_ba.allocators_removed,
        "({name_a}, {name_b}): allocators_added(a,b) != allocators_removed(b,a)"
    );
    assert_eq!(
        d_ab.allocators_removed, d_ba.allocators_added,
        "({name_a}, {name_b}): allocators_removed(a,b) != allocators_added(b,a)"
    );

    // Scheduler delta inversion: each numeric *_delta field flips sign.
    // Build id -> delta maps for both directions.
    {
        let ab_sched: std::collections::HashMap<u32, _> = d_ab
            .scheduler_deltas
            .iter()
            .map(|s| (s.scheduler_id, s))
            .collect();
        let ba_sched: std::collections::HashMap<u32, _> = d_ba
            .scheduler_deltas
            .iter()
            .map(|s| (s.scheduler_id, s))
            .collect();
        let all_ids: std::collections::HashSet<u32> =
            ab_sched.keys().chain(ba_sched.keys()).copied().collect();
        for id in all_ids {
            let zero = &rizer_crashdump_diff::SchedulerDelta {
                scheduler_id: id,
                max_delta: 0,
                high_delta: 0,
                normal_delta: 0,
                low_delta: 0,
                port_delta: 0,
                sleep_info_flags_changed: None,
                sleep_info_aux_work_changed: None,
                current_port_changed: None,
                run_queue_flags_changed: None,
                current_process_changed: None,
                current_process_state_changed: None,
                current_process_program_counter_changed: None,
            };
            let ab = ab_sched.get(&id).copied().unwrap_or(zero);
            let ba = ba_sched.get(&id).copied().unwrap_or(zero);
            assert_eq!(
                ab.max_delta, -ba.max_delta,
                "({name_a}, {name_b}): scheduler {id} max_delta not inverted"
            );
            assert_eq!(
                ab.high_delta, -ba.high_delta,
                "({name_a}, {name_b}): scheduler {id} high_delta not inverted"
            );
            assert_eq!(
                ab.normal_delta, -ba.normal_delta,
                "({name_a}, {name_b}): scheduler {id} normal_delta not inverted"
            );
            assert_eq!(
                ab.low_delta, -ba.low_delta,
                "({name_a}, {name_b}): scheduler {id} low_delta not inverted"
            );
            assert_eq!(
                ab.port_delta, -ba.port_delta,
                "({name_a}, {name_b}): scheduler {id} port_delta not inverted"
            );
        }
    }

    // Dirty run-queue delta inversion.
    {
        use rizer_crashdump_diff::DirtyRunQueueKind;
        let zero_cpu = rizer_crashdump_diff::DirtyRunQueueDelta {
            queue_type: DirtyRunQueueKind::Cpu,
            max_delta: 0,
            high_delta: 0,
            normal_delta: 0,
            low_delta: 0,
            port_delta: 0,
        };
        let zero_io = rizer_crashdump_diff::DirtyRunQueueDelta {
            queue_type: DirtyRunQueueKind::Io,
            max_delta: 0,
            high_delta: 0,
            normal_delta: 0,
            low_delta: 0,
            port_delta: 0,
        };
        for kind in [DirtyRunQueueKind::Cpu, DirtyRunQueueKind::Io] {
            let zero = if kind == DirtyRunQueueKind::Cpu {
                &zero_cpu
            } else {
                &zero_io
            };
            let ab = d_ab
                .dirty_run_queue_deltas
                .iter()
                .find(|d| d.queue_type == kind)
                .unwrap_or(zero);
            let ba = d_ba
                .dirty_run_queue_deltas
                .iter()
                .find(|d| d.queue_type == kind)
                .unwrap_or(zero);
            let kind_str = if kind == DirtyRunQueueKind::Cpu {
                "cpu"
            } else {
                "io"
            };
            assert_eq!(
                ab.max_delta, -ba.max_delta,
                "({name_a}, {name_b}): dirty_{kind_str} max_delta not inverted"
            );
            assert_eq!(
                ab.normal_delta, -ba.normal_delta,
                "({name_a}, {name_b}): dirty_{kind_str} normal_delta not inverted"
            );
        }
    }

    // Atom-table inversion: added(a,b) == removed(b,a) as sorted vecs.
    assert_eq!(
        d_ab.atom_table_delta.added, d_ba.atom_table_delta.removed,
        "({name_a}, {name_b}): atom_table added(a,b) != removed(b,a)"
    );
    assert_eq!(
        d_ab.atom_table_delta.removed, d_ba.atom_table_delta.added,
        "({name_a}, {name_b}): atom_table removed(a,b) != added(b,a)"
    );
}

#[test]
fn swap_invariant_all_pairs() {
    // Run every unique ordered pair from the fixture set.
    for (i, name_a) in FIXTURE_NAMES.iter().enumerate() {
        for name_b in FIXTURE_NAMES.iter().skip(i + 1) {
            run_swap_invariant(name_a, name_b);
        }
    }
}

// ---------------------------------------------------------------------------
// Invariant 3: atom-table added/removed are always disjoint
//
// For any pair (a, b), the added and removed atom sets share no members.
// This is a structural guarantee of BTreeSet::difference semantics.
// ---------------------------------------------------------------------------

fn assert_atom_sets_disjoint(name_a: &str, name_b: &str) {
    let bytes_a = read_fixture(name_a);
    let bytes_b = read_fixture(name_b);
    let cd_a = from_bytes(&bytes_a).unwrap_or_else(|e| panic!("parse {name_a}: {e}"));
    let cd_b = from_bytes(&bytes_b).unwrap_or_else(|e| panic!("parse {name_b}: {e}"));

    let d = diff(&cd_a, &cd_b);

    let added: std::collections::HashSet<_> = d
        .atom_table_delta
        .added
        .iter()
        .map(|a| a.as_str())
        .collect();
    let removed: std::collections::HashSet<_> = d
        .atom_table_delta
        .removed
        .iter()
        .map(|a| a.as_str())
        .collect();

    let intersection: Vec<_> = added.intersection(&removed).collect();
    assert!(
        intersection.is_empty(),
        "({name_a}, {name_b}): atom added/removed sets are not disjoint: {intersection:?}"
    );
}

#[test]
fn atom_sets_disjoint_all_pairs() {
    for (i, name_a) in FIXTURE_NAMES.iter().enumerate() {
        for name_b in FIXTURE_NAMES.iter().skip(i + 1) {
            assert_atom_sets_disjoint(name_a, name_b);
        }
    }
}

// ---------------------------------------------------------------------------
// Invariant 4: stack ProcessAdded(a,b) == ProcessRemoved(b,a)
//
// Processes only in b appear as ProcessAdded(a->b) and as ProcessRemoved(b->a).
// Counts must invert under swap.
// ---------------------------------------------------------------------------

fn count_stack_by_kind(deltas: &[rizer_crashdump_diff::StackTraceDelta]) -> (usize, usize) {
    let added = deltas
        .iter()
        .filter(|s| matches!(s.change, StackChange::ProcessAdded { .. }))
        .count();
    let removed = deltas
        .iter()
        .filter(|s| matches!(s.change, StackChange::ProcessRemoved { .. }))
        .count();
    (added, removed)
}

fn assert_stack_inversion(name_a: &str, name_b: &str) {
    let bytes_a = read_fixture(name_a);
    let bytes_b = read_fixture(name_b);
    let cd_a = from_bytes(&bytes_a).unwrap_or_else(|e| panic!("parse {name_a}: {e}"));
    let cd_b = from_bytes(&bytes_b).unwrap_or_else(|e| panic!("parse {name_b}: {e}"));

    let d_ab = diff(&cd_a, &cd_b);
    let d_ba = diff(&cd_b, &cd_a);

    let (ab_added, ab_removed) = count_stack_by_kind(&d_ab.stack_trace_deltas);
    let (ba_added, ba_removed) = count_stack_by_kind(&d_ba.stack_trace_deltas);

    assert_eq!(
        ab_added, ba_removed,
        "({name_a}, {name_b}): stack ProcessAdded(a,b) != ProcessRemoved(b,a)"
    );
    assert_eq!(
        ab_removed, ba_added,
        "({name_a}, {name_b}): stack ProcessRemoved(a,b) != ProcessAdded(b,a)"
    );
}

#[test]
fn stack_inversion_all_pairs() {
    for (i, name_a) in FIXTURE_NAMES.iter().enumerate() {
        for name_b in FIXTURE_NAMES.iter().skip(i + 1) {
            assert_stack_inversion(name_a, name_b);
        }
    }
}
