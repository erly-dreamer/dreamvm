//! Core diff computation over two [`rizer_crashdump::CrashDump`] values.
//!
//! Each axis has a private helper; the public entry point is [`diff`].

use std::collections::{BTreeSet, HashMap};

use rizer_crashdump::{CrashDump, EtsTableEntry, LoadedModuleEntry, MemoryInfo, MfaArgsKind};

use crate::types::{
    AllocatorDelta, AllocatorOptionChange, AllocatorStatChange, AtomTableDelta, CrashDumpDiff,
    DirtyRunQueueDelta, DirtyRunQueueKind, EtsChange, EtsTableDelta, HeaderDelta, HeapDelta,
    MemoryCategoryDelta, ModuleChange, ModuleDelta, SchedulerDelta, SpawnedAsDelta, StackChange,
    StackTraceDelta, StatChange,
};

/// Walk two crash dumps once and produce a [`CrashDumpDiff`].
///
/// Total over both inputs. Both dumps must already be parsed; the diff
/// itself cannot fail. Missing fields on either side surface as zero or
/// `None` per the per-axis semantics documented in the scope doc.
///
/// See `docs/crates/rizer-crashdump-diff.md` for full diff semantics.
pub fn diff<'a>(a: &CrashDump<'a>, b: &CrashDump<'a>) -> CrashDumpDiff {
    let (allocator_deltas, allocators_added, allocators_removed) = compute_allocator_deltas(a, b);
    CrashDumpDiff {
        header: compute_header_delta(a, b),
        memory: compute_memory_deltas(a, b),
        process_count_delta: b.processes.processes.len() as i64
            - a.processes.processes.len() as i64,
        heap_deltas: compute_heap_deltas(a, b),
        modules: compute_module_deltas(a, b),
        spawned_as: compute_spawned_as_deltas(a, b),
        ets_tables: compute_ets_deltas(a, b),
        scheduler_deltas: compute_scheduler_deltas(a, b),
        dirty_run_queue_deltas: compute_dirty_run_queue_deltas(a, b),
        allocator_deltas,
        allocators_added,
        allocators_removed,
        atom_table_delta: compute_atom_table_delta(a, b),
        stack_trace_deltas: compute_stack_trace_deltas(a, b),
    }
}

// ---------------------------------------------------------------------------
// Header
// ---------------------------------------------------------------------------

fn compute_header_delta<'a>(a: &CrashDump<'a>, b: &CrashDump<'a>) -> HeaderDelta {
    HeaderDelta {
        slogan_changed: a.header.slogan != b.header.slogan,
        slogan_a: a.header.slogan.clone(),
        slogan_b: b.header.slogan.clone(),
        system_version_changed: a.header.system_version != b.header.system_version,
        system_version_a: a.header.system_version.clone(),
        system_version_b: b.header.system_version.clone(),
        created_a: a.header.created.clone(),
        created_b: b.header.created.clone(),
        atom_count_changed: a.header.atom_count != b.header.atom_count,
        atom_count_a: a.header.atom_count,
        atom_count_b: b.header.atom_count,
        triggering_thread_changed: a.header.triggering_thread != b.header.triggering_thread,
        triggering_thread_a: a.header.triggering_thread.clone(),
        triggering_thread_b: b.header.triggering_thread.clone(),
        taints_changed: a.header.taints != b.header.taints,
        taints_a: a.header.taints.clone(),
        taints_b: b.header.taints.clone(),
    }
}

// ---------------------------------------------------------------------------
// Memory
// ---------------------------------------------------------------------------

fn compute_memory_deltas<'a>(a: &CrashDump<'a>, b: &CrashDump<'a>) -> Vec<MemoryCategoryDelta> {
    let a_map = memory_to_map(&a.memory);
    let b_map = memory_to_map(&b.memory);

    // Set union of all category names, sorted for determinism.
    let mut all_keys: Vec<String> = a_map
        .keys()
        .chain(b_map.keys())
        .cloned()
        .collect::<std::collections::HashSet<_>>()
        .into_iter()
        .collect();
    all_keys.sort_unstable();

    all_keys
        .into_iter()
        .filter_map(|name| {
            let bytes_a = a_map.get(name.as_str()).copied().unwrap_or(0);
            let bytes_b = b_map.get(name.as_str()).copied().unwrap_or(0);
            let delta = bytes_b as i64 - bytes_a as i64;
            // Omit unchanged buckets so the identity property holds:
            // diff(x, x).memory is empty.
            if delta == 0 {
                return None;
            }
            let pct_change = if bytes_a > 0 {
                Some((delta as f64 / bytes_a as f64) * 100.0)
            } else {
                None
            };
            Some(MemoryCategoryDelta {
                name,
                bytes_a,
                bytes_b,
                delta,
                pct_change,
            })
        })
        .collect()
}

fn memory_to_map(mem: &MemoryInfo) -> HashMap<String, u64> {
    let mut map = HashMap::new();
    if let Some(v) = mem.total {
        map.insert("total".to_string(), v);
    }
    if let Some(v) = mem.processes {
        map.insert("processes".to_string(), v);
    }
    if let Some(v) = mem.system {
        map.insert("system".to_string(), v);
    }
    if let Some(v) = mem.atom {
        map.insert("atom".to_string(), v);
    }
    if let Some(v) = mem.binary {
        map.insert("binary".to_string(), v);
    }
    if let Some(v) = mem.code {
        map.insert("code".to_string(), v);
    }
    if let Some(v) = mem.ets {
        map.insert("ets".to_string(), v);
    }
    for (name, val) in &mem.other {
        map.insert(name.clone(), *val);
    }
    map
}

// ---------------------------------------------------------------------------
// Heap deltas (Fix 1: old_heap, heap_unused, old_heap_unused)
// ---------------------------------------------------------------------------

fn compute_heap_deltas<'a>(a: &CrashDump<'a>, b: &CrashDump<'a>) -> Vec<HeapDelta> {
    // Build pid-string -> entry map for side a. We key by pid string so
    // the same pid in two dumps (same node, creation-agnostic) matches.
    let a_by_pid: HashMap<String, _> = a
        .processes
        .processes
        .iter()
        .map(|p| (p.pid.to_string(), p))
        .collect();

    let mut deltas: Vec<HeapDelta> = Vec::new();

    for proc_b in &b.processes.processes {
        let pid_str = proc_b.pid.to_string();
        let Some(proc_a) = a_by_pid.get(&pid_str) else {
            continue;
        };
        let heap_a = proc_a.heap_total_words;
        let heap_b = proc_b.heap_total_words;
        let delta = heap_b as i64 - heap_a as i64;

        // Compute the optional sub-deltas.
        let old_heap_delta = match (proc_a.old_heap_words, proc_b.old_heap_words) {
            (Some(a_old), Some(b_old)) => Some(b_old as i64 - a_old as i64),
            _ => None,
        };
        let heap_unused_delta = match (proc_a.heap_unused, proc_b.heap_unused) {
            (Some(a_u), Some(b_u)) => Some(b_u as i64 - a_u as i64),
            _ => None,
        };
        let old_heap_unused_delta = match (proc_a.old_heap_unused, proc_b.old_heap_unused) {
            (Some(a_u), Some(b_u)) => Some(b_u as i64 - a_u as i64),
            _ => None,
        };

        // Emit when at least one delta is non-zero (young heap, old heap,
        // or either unused field).
        let any_change = delta != 0
            || old_heap_delta.is_some_and(|d| d != 0)
            || heap_unused_delta.is_some_and(|d| d != 0)
            || old_heap_unused_delta.is_some_and(|d| d != 0);

        if !any_change {
            continue;
        }

        let pct_change = if heap_a > 0 {
            Some((delta as f64 / heap_a as f64) * 100.0)
        } else {
            None
        };
        deltas.push(HeapDelta {
            pid: proc_b.pid.clone(),
            registered_name: proc_b.registered_name.clone(),
            registered_name_a: proc_a.registered_name.clone(),
            spawned_as: proc_b.spawned_as.as_ref().map(format_mfa),
            heap_words_a: heap_a,
            heap_words_b: heap_b,
            delta,
            pct_change,
            old_heap_delta,
            heap_unused_delta,
            old_heap_unused_delta,
        });
    }

    // Sort: delta.abs() descending, pid string tie-break ascending.
    deltas.sort_by(|x, y| {
        y.delta
            .unsigned_abs()
            .cmp(&x.delta.unsigned_abs())
            .then_with(|| x.pid.to_string().cmp(&y.pid.to_string()))
    });

    deltas
}

// ---------------------------------------------------------------------------
// Module deltas (Fix 7: Removed carries old_code_size)
// ---------------------------------------------------------------------------

fn compute_module_deltas<'a>(a: &CrashDump<'a>, b: &CrashDump<'a>) -> Vec<ModuleDelta> {
    let a_map: HashMap<String, &LoadedModuleEntry> = a
        .loaded_modules
        .modules
        .iter()
        .map(|m| (m.module.as_str().to_string(), m))
        .collect();
    let b_map: HashMap<String, &LoadedModuleEntry> = b
        .loaded_modules
        .modules
        .iter()
        .map(|m| (m.module.as_str().to_string(), m))
        .collect();

    let mut all_names: Vec<String> = a_map
        .keys()
        .chain(b_map.keys())
        .cloned()
        .collect::<std::collections::HashSet<_>>()
        .into_iter()
        .collect();
    all_names.sort_unstable();

    let mut deltas = Vec::new();

    for name in &all_names {
        let a_entry = a_map.get(name.as_str());
        let b_entry = b_map.get(name.as_str());

        match (a_entry, b_entry) {
            (None, Some(b_mod)) => {
                // Only in b. If b has old code, it was hot-loaded.
                let change = if b_mod.old_code_size.unwrap_or(0) > 0 {
                    ModuleChange::HotCodeLoad {
                        current_size: b_mod.current_code_size,
                        old_code_size: b_mod.old_code_size.unwrap_or(0),
                    }
                } else {
                    ModuleChange::Added {
                        current_code_size: b_mod.current_code_size,
                    }
                };
                deltas.push(ModuleDelta {
                    module: b_mod.module.clone(),
                    change,
                });
            }
            (Some(a_mod), None) => {
                deltas.push(ModuleDelta {
                    module: a_mod.module.clone(),
                    change: ModuleChange::Removed {
                        code_size: a_mod.current_code_size,
                        old_code_size: a_mod.old_code_size,
                    },
                });
            }
            (Some(a_mod), Some(b_mod)) => {
                // Both present. HotCodeLoad wins over VersionChanged.
                let hot_loaded = b_mod.old_code_size.unwrap_or(0) > 0;
                let version_changed = a_mod.current_code_size != b_mod.current_code_size
                    || a_mod.old_code_size != b_mod.old_code_size;

                if hot_loaded {
                    deltas.push(ModuleDelta {
                        module: b_mod.module.clone(),
                        change: ModuleChange::HotCodeLoad {
                            current_size: b_mod.current_code_size,
                            old_code_size: b_mod.old_code_size.unwrap_or(0),
                        },
                    });
                } else if version_changed {
                    deltas.push(ModuleDelta {
                        module: b_mod.module.clone(),
                        change: ModuleChange::VersionChanged {
                            old_current: a_mod.current_code_size,
                            old_old: a_mod.old_code_size,
                            new_current: b_mod.current_code_size,
                            new_old: b_mod.old_code_size,
                        },
                    });
                }
                // No delta when both sides are identical: skip.
            }
            (None, None) => {}
        }
    }

    deltas
}

// ---------------------------------------------------------------------------
// Spawned-as deltas
// ---------------------------------------------------------------------------

fn compute_spawned_as_deltas<'a>(a: &CrashDump<'a>, b: &CrashDump<'a>) -> Vec<SpawnedAsDelta> {
    let a_counts = count_spawned_as(a);
    let b_counts = count_spawned_as(b);

    // Set union of all MFA strings; only emit entries that differ.
    let mut all_mfas: Vec<String> = a_counts
        .keys()
        .chain(b_counts.keys())
        .cloned()
        .collect::<std::collections::HashSet<_>>()
        .into_iter()
        .collect();
    all_mfas.sort_unstable();

    let mut deltas = Vec::new();

    for mfa in all_mfas {
        let before = a_counts.get(mfa.as_str()).copied().unwrap_or(0);
        let after = b_counts.get(mfa.as_str()).copied().unwrap_or(0);
        if before != after {
            deltas.push(SpawnedAsDelta {
                mfa,
                before_count: before,
                after_count: after,
            });
        }
    }

    deltas
}

fn count_spawned_as<'a>(dump: &CrashDump<'a>) -> HashMap<String, usize> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for proc in &dump.processes.processes {
        if let Some(ref mfa) = proc.spawned_as {
            let key = format_mfa(mfa);
            *counts.entry(key).or_insert(0) += 1;
        }
    }
    counts
}

fn format_mfa(mfa: &rizer_crashdump::MfaArgs<'_>) -> String {
    let args = match &mfa.args {
        MfaArgsKind::Source(s) => s.to_string(),
        MfaArgsKind::Arity(n) => n.to_string(),
    };
    format!("{}:{}/{}", mfa.module.as_str(), mfa.function.as_str(), args)
}

// ---------------------------------------------------------------------------
// ETS deltas (Fix 2: hash-distribution metrics; Fix 5: Fragmented variant)
// ---------------------------------------------------------------------------

/// Compute hash-distribution and table-state deltas from two ETS entries.
/// Returns a tuple of all the extra fields used by Grew/Shrunk/Fragmented.
#[allow(clippy::type_complexity)]
fn ets_distribution_fields(
    a_tbl: &EtsTableEntry<'_>,
    b_tbl: &EtsTableEntry<'_>,
) -> (
    Option<i64>,              // buckets_delta
    Option<f64>,              // chain_length_avg_delta
    Option<i64>,              // chain_length_max_delta
    Option<i64>,              // chain_length_min_delta
    Option<f64>,              // chain_length_std_dev_delta
    Option<f64>,              // chain_length_expected_std_dev_delta
    Option<(bool, bool)>,     // fixed_changed
    Option<(bool, bool)>,     // compressed_changed
    Option<(String, String)>, // write_concurrency_changed
    Option<(bool, bool)>,     // read_concurrency_changed
    Option<(String, String)>, // protection_changed
) {
    let buckets_delta = match (a_tbl.buckets, b_tbl.buckets) {
        (Some(a), Some(b)) => Some(b as i64 - a as i64),
        _ => None,
    };
    let chain_length_avg_delta = match (a_tbl.chain_length_avg, b_tbl.chain_length_avg) {
        (Some(a), Some(b)) => Some(b - a),
        _ => None,
    };
    let chain_length_max_delta = match (a_tbl.chain_length_max, b_tbl.chain_length_max) {
        (Some(a), Some(b)) => Some(b as i64 - a as i64),
        _ => None,
    };
    let chain_length_min_delta = match (a_tbl.chain_length_min, b_tbl.chain_length_min) {
        (Some(a), Some(b)) => Some(b as i64 - a as i64),
        _ => None,
    };
    let chain_length_std_dev_delta = match (a_tbl.chain_length_std_dev, b_tbl.chain_length_std_dev)
    {
        (Some(a), Some(b)) => Some(b - a),
        _ => None,
    };
    let chain_length_expected_std_dev_delta = match (
        a_tbl.chain_length_expected_std_dev,
        b_tbl.chain_length_expected_std_dev,
    ) {
        (Some(a), Some(b)) => Some(b - a),
        _ => None,
    };
    let fixed_changed = match (a_tbl.fixed, b_tbl.fixed) {
        (Some(a), Some(b)) if a != b => Some((a, b)),
        _ => None,
    };
    let compressed_changed = match (a_tbl.compressed, b_tbl.compressed) {
        (Some(a), Some(b)) if a != b => Some((a, b)),
        _ => None,
    };
    let write_concurrency_changed = match (&a_tbl.write_concurrency, &b_tbl.write_concurrency) {
        (Some(a), Some(b)) if a != b => Some((a.clone(), b.clone())),
        _ => None,
    };
    let read_concurrency_changed = match (a_tbl.read_concurrency, b_tbl.read_concurrency) {
        (Some(a), Some(b)) if a != b => Some((a, b)),
        _ => None,
    };
    let protection_changed = if a_tbl.protection != b_tbl.protection {
        Some((a_tbl.protection.to_string(), b_tbl.protection.to_string()))
    } else {
        None
    };

    (
        buckets_delta,
        chain_length_avg_delta,
        chain_length_max_delta,
        chain_length_min_delta,
        chain_length_std_dev_delta,
        chain_length_expected_std_dev_delta,
        fixed_changed,
        compressed_changed,
        write_concurrency_changed,
        read_concurrency_changed,
        protection_changed,
    )
}

fn compute_ets_deltas<'a>(a: &CrashDump<'a>, b: &CrashDump<'a>) -> Vec<EtsTableDelta> {
    // Key: registered-name string -> entry. Skip unnamed tables.
    let a_map: HashMap<String, &EtsTableEntry<'_>> = a
        .ets_tables
        .tables
        .iter()
        .filter_map(|t| {
            t.registered_name
                .as_ref()
                .map(|n| (n.as_str().to_string(), t))
        })
        .collect();
    let b_map: HashMap<String, &EtsTableEntry<'_>> = b
        .ets_tables
        .tables
        .iter()
        .filter_map(|t| {
            t.registered_name
                .as_ref()
                .map(|n| (n.as_str().to_string(), t))
        })
        .collect();

    let mut all_names: Vec<String> = a_map
        .keys()
        .chain(b_map.keys())
        .cloned()
        .collect::<std::collections::HashSet<_>>()
        .into_iter()
        .collect();
    all_names.sort_unstable();

    let mut deltas = Vec::new();

    for name in &all_names {
        let a_entry = a_map.get(name.as_str());
        let b_entry = b_map.get(name.as_str());

        match (a_entry, b_entry) {
            (None, Some(b_tbl)) => {
                deltas.push(EtsTableDelta {
                    name: b_tbl.registered_name.clone().unwrap(),
                    change: EtsChange::Added {
                        size: b_tbl.size,
                        memory_bytes: b_tbl.memory_bytes,
                    },
                });
            }
            (Some(a_tbl), None) => {
                deltas.push(EtsTableDelta {
                    name: a_tbl.registered_name.clone().unwrap(),
                    change: EtsChange::Removed {
                        size: a_tbl.size,
                        memory_bytes: a_tbl.memory_bytes,
                    },
                });
            }
            (Some(a_tbl), Some(b_tbl)) => {
                if a_tbl.size == b_tbl.size && a_tbl.memory_bytes == b_tbl.memory_bytes {
                    // Check whether any distribution/flag fields changed even
                    // with identical size+memory.
                    let (
                        buckets_delta,
                        chain_length_avg_delta,
                        chain_length_max_delta,
                        chain_length_min_delta,
                        chain_length_std_dev_delta,
                        chain_length_expected_std_dev_delta,
                        fixed_changed,
                        compressed_changed,
                        write_concurrency_changed,
                        read_concurrency_changed,
                        protection_changed,
                    ) = ets_distribution_fields(a_tbl, b_tbl);

                    let dist_changed = buckets_delta.is_some_and(|d| d != 0)
                        || chain_length_avg_delta.is_some_and(|d| d != 0.0)
                        || chain_length_max_delta.is_some_and(|d| d != 0)
                        || chain_length_min_delta.is_some_and(|d| d != 0)
                        || chain_length_std_dev_delta.is_some_and(|d| d != 0.0)
                        || chain_length_expected_std_dev_delta.is_some_and(|d| d != 0.0)
                        || fixed_changed.is_some()
                        || compressed_changed.is_some()
                        || write_concurrency_changed.is_some()
                        || read_concurrency_changed.is_some()
                        || protection_changed.is_some();

                    if !dist_changed {
                        // Truly no change.
                        continue;
                    }

                    // Size and memory identical but distribution fields differ.
                    // Classify as Grew (neutral, zero size_delta=0 mem_delta=0).
                    deltas.push(EtsTableDelta {
                        name: b_tbl.registered_name.clone().unwrap(),
                        change: EtsChange::Grew {
                            old_size: a_tbl.size,
                            new_size: b_tbl.size,
                            old_memory: a_tbl.memory_bytes,
                            new_memory: b_tbl.memory_bytes,
                            buckets_delta,
                            chain_length_avg_delta,
                            chain_length_max_delta,
                            chain_length_min_delta,
                            chain_length_std_dev_delta,
                            chain_length_expected_std_dev_delta,
                            fixed_changed,
                            compressed_changed,
                            write_concurrency_changed,
                            read_concurrency_changed,
                            protection_changed,
                        },
                    });
                    continue;
                }

                let size_delta = b_tbl.size as i64 - a_tbl.size as i64;
                let mem_delta = b_tbl.memory_bytes as i64 - a_tbl.memory_bytes as i64;

                let (
                    buckets_delta,
                    chain_length_avg_delta,
                    chain_length_max_delta,
                    chain_length_min_delta,
                    chain_length_std_dev_delta,
                    chain_length_expected_std_dev_delta,
                    fixed_changed,
                    compressed_changed,
                    write_concurrency_changed,
                    read_concurrency_changed,
                    protection_changed,
                ) = ets_distribution_fields(a_tbl, b_tbl);

                // Fragmented: size and memory moved in opposite directions.
                let change =
                    if size_delta != 0 && mem_delta != 0 && (size_delta > 0) != (mem_delta > 0) {
                        EtsChange::Fragmented {
                            old_size: a_tbl.size,
                            new_size: b_tbl.size,
                            old_memory: a_tbl.memory_bytes,
                            new_memory: b_tbl.memory_bytes,
                            buckets_delta,
                            chain_length_avg_delta,
                            chain_length_max_delta,
                            chain_length_min_delta,
                            chain_length_std_dev_delta,
                            chain_length_expected_std_dev_delta,
                            fixed_changed,
                            compressed_changed,
                            write_concurrency_changed,
                            read_concurrency_changed,
                            protection_changed,
                        }
                    } else if size_delta > 0 || (size_delta == 0 && mem_delta > 0) {
                        EtsChange::Grew {
                            old_size: a_tbl.size,
                            new_size: b_tbl.size,
                            old_memory: a_tbl.memory_bytes,
                            new_memory: b_tbl.memory_bytes,
                            buckets_delta,
                            chain_length_avg_delta,
                            chain_length_max_delta,
                            chain_length_min_delta,
                            chain_length_std_dev_delta,
                            chain_length_expected_std_dev_delta,
                            fixed_changed,
                            compressed_changed,
                            write_concurrency_changed,
                            read_concurrency_changed,
                            protection_changed,
                        }
                    } else {
                        EtsChange::Shrunk {
                            old_size: a_tbl.size,
                            new_size: b_tbl.size,
                            old_memory: a_tbl.memory_bytes,
                            new_memory: b_tbl.memory_bytes,
                            buckets_delta,
                            chain_length_avg_delta,
                            chain_length_max_delta,
                            chain_length_min_delta,
                            chain_length_std_dev_delta,
                            chain_length_expected_std_dev_delta,
                            fixed_changed,
                            compressed_changed,
                            write_concurrency_changed,
                            read_concurrency_changed,
                            protection_changed,
                        }
                    };
                deltas.push(EtsTableDelta {
                    name: b_tbl.registered_name.clone().unwrap(),
                    change,
                });
            }
            (None, None) => {}
        }
    }

    deltas
}

// ---------------------------------------------------------------------------
// Scheduler deltas (Fix 4: sleep flags, current process, run-queue flags)
// ---------------------------------------------------------------------------

fn compute_scheduler_deltas<'a>(a: &CrashDump<'a>, b: &CrashDump<'a>) -> Vec<SchedulerDelta> {
    // Index a-side by scheduler_id.
    let a_map: HashMap<u32, _> = a.schedulers.iter().map(|s| (s.scheduler_id, s)).collect();

    let mut deltas: Vec<SchedulerDelta> = Vec::new();

    for sched_b in &b.schedulers {
        let Some(sched_a) = a_map.get(&sched_b.scheduler_id) else {
            // Only in b: scheduler count is node-stable; skip unmatched.
            continue;
        };

        let max_delta =
            i64::from(sched_b.run_queue_max_length) - i64::from(sched_a.run_queue_max_length);
        let high_delta =
            i64::from(sched_b.run_queue_high_length) - i64::from(sched_a.run_queue_high_length);
        let normal_delta =
            i64::from(sched_b.run_queue_normal_length) - i64::from(sched_a.run_queue_normal_length);
        let low_delta =
            i64::from(sched_b.run_queue_low_length) - i64::from(sched_a.run_queue_low_length);
        let port_delta =
            i64::from(sched_b.run_queue_port_length) - i64::from(sched_a.run_queue_port_length);

        let sleep_info_flags_changed = if sched_a.sleep_info_flags != sched_b.sleep_info_flags {
            Some((
                sched_a.sleep_info_flags.clone(),
                sched_b.sleep_info_flags.clone(),
            ))
        } else {
            None
        };
        let sleep_info_aux_work_changed =
            if sched_a.sleep_info_aux_work != sched_b.sleep_info_aux_work {
                Some((
                    sched_a.sleep_info_aux_work.clone(),
                    sched_b.sleep_info_aux_work.clone(),
                ))
            } else {
                None
            };
        let current_port_changed = if sched_a.current_port != sched_b.current_port {
            Some((sched_a.current_port.clone(), sched_b.current_port.clone()))
        } else {
            None
        };
        let run_queue_flags_changed = if sched_a.run_queue_flags != sched_b.run_queue_flags {
            Some((
                sched_a.run_queue_flags.clone(),
                sched_b.run_queue_flags.clone(),
            ))
        } else {
            None
        };
        let current_process_changed = if sched_a.current_process != sched_b.current_process {
            Some((
                sched_a.current_process.clone(),
                sched_b.current_process.clone(),
            ))
        } else {
            None
        };
        let current_process_state_changed =
            if sched_a.current_process_state != sched_b.current_process_state {
                Some((
                    sched_a.current_process_state.clone(),
                    sched_b.current_process_state.clone(),
                ))
            } else {
                None
            };
        let current_process_program_counter_changed =
            if sched_a.current_process_program_counter != sched_b.current_process_program_counter {
                Some((
                    sched_a.current_process_program_counter.clone(),
                    sched_b.current_process_program_counter.clone(),
                ))
            } else {
                None
            };

        // Only emit when at least one field changed.
        if max_delta == 0
            && high_delta == 0
            && normal_delta == 0
            && low_delta == 0
            && port_delta == 0
            && sleep_info_flags_changed.is_none()
            && sleep_info_aux_work_changed.is_none()
            && current_port_changed.is_none()
            && run_queue_flags_changed.is_none()
            && current_process_changed.is_none()
            && current_process_state_changed.is_none()
            && current_process_program_counter_changed.is_none()
        {
            continue;
        }

        deltas.push(SchedulerDelta {
            scheduler_id: sched_b.scheduler_id,
            max_delta,
            high_delta,
            normal_delta,
            low_delta,
            port_delta,
            sleep_info_flags_changed,
            sleep_info_aux_work_changed,
            current_port_changed,
            run_queue_flags_changed,
            current_process_changed,
            current_process_state_changed,
            current_process_program_counter_changed,
        });
    }

    // Sort ascending by scheduler_id for determinism.
    deltas.sort_by_key(|d| d.scheduler_id);
    deltas
}

fn compute_dirty_run_queue_deltas<'a>(
    a: &CrashDump<'a>,
    b: &CrashDump<'a>,
) -> Vec<DirtyRunQueueDelta> {
    let mut deltas = Vec::new();

    let mut maybe_push = |kind: DirtyRunQueueKind,
                          a_rq: &rizer_crashdump::DirtyRunQueue,
                          b_rq: &rizer_crashdump::DirtyRunQueue| {
        let max_delta = i64::from(b_rq.run_queue_max_length) - i64::from(a_rq.run_queue_max_length);
        let high_delta =
            i64::from(b_rq.run_queue_high_length) - i64::from(a_rq.run_queue_high_length);
        let normal_delta =
            i64::from(b_rq.run_queue_normal_length) - i64::from(a_rq.run_queue_normal_length);
        let low_delta = i64::from(b_rq.run_queue_low_length) - i64::from(a_rq.run_queue_low_length);
        let port_delta =
            i64::from(b_rq.run_queue_port_length) - i64::from(a_rq.run_queue_port_length);

        if max_delta != 0
            || high_delta != 0
            || normal_delta != 0
            || low_delta != 0
            || port_delta != 0
        {
            deltas.push(DirtyRunQueueDelta {
                queue_type: kind,
                max_delta,
                high_delta,
                normal_delta,
                low_delta,
                port_delta,
            });
        }
    };

    if let (Some(a_cpu), Some(b_cpu)) = (&a.dirty_cpu_run_queue, &b.dirty_cpu_run_queue) {
        maybe_push(DirtyRunQueueKind::Cpu, a_cpu, b_cpu);
    }
    if let (Some(a_io), Some(b_io)) = (&a.dirty_io_run_queue, &b.dirty_io_run_queue) {
        maybe_push(DirtyRunQueueKind::Io, a_io, b_io);
    }

    deltas
}

// ---------------------------------------------------------------------------
// Allocator deltas (Fix 6: options and versions)
// ---------------------------------------------------------------------------

fn compute_allocator_deltas<'a>(
    a: &CrashDump<'a>,
    b: &CrashDump<'a>,
) -> (Vec<AllocatorDelta>, Vec<String>, Vec<String>) {
    // Build name -> AllocatorInfo maps for each side.
    // First-wins for duplicate names: real allocator sections do not
    // duplicate names, but if they do, we keep the first occurrence.
    let mut a_map: HashMap<String, &rizer_crashdump::AllocatorInfo> = HashMap::new();
    for alloc in &a.allocators {
        a_map.entry(alloc.name.clone()).or_insert(alloc);
    }
    let mut b_map: HashMap<String, &rizer_crashdump::AllocatorInfo> = HashMap::new();
    for alloc in &b.allocators {
        b_map.entry(alloc.name.clone()).or_insert(alloc);
    }

    let mut allocators_removed: Vec<String> = Vec::new();
    let mut allocators_added: Vec<String> = Vec::new();
    let mut allocator_deltas: Vec<AllocatorDelta> = Vec::new();

    let mut all_names: Vec<String> = a_map
        .keys()
        .chain(b_map.keys())
        .cloned()
        .collect::<std::collections::HashSet<_>>()
        .into_iter()
        .collect();
    all_names.sort_unstable();

    for name in &all_names {
        match (a_map.get(name.as_str()), b_map.get(name.as_str())) {
            (Some(_), None) => allocators_removed.push(name.clone()),
            (None, Some(_)) => allocators_added.push(name.clone()),
            (Some(a_alloc), Some(b_alloc)) => {
                let stat_changes = diff_stats(&a_alloc.stats, &b_alloc.stats);
                let options_changes = diff_options(&a_alloc.options, &b_alloc.options);
                let versions_changed = if a_alloc.versions != b_alloc.versions {
                    Some((a_alloc.versions.clone(), b_alloc.versions.clone()))
                } else {
                    None
                };

                if !stat_changes.is_empty()
                    || !options_changes.is_empty()
                    || versions_changed.is_some()
                {
                    allocator_deltas.push(AllocatorDelta {
                        name: name.clone(),
                        stat_changes,
                        options_changes,
                        versions_changed,
                    });
                }
            }
            (None, None) => {}
        }
    }

    (allocator_deltas, allocators_added, allocators_removed)
}

/// Diff two stat vecs (Vec<(key, value)>) and return per-key changes.
///
/// First-wins policy for duplicate keys within a single vec: real allocator
/// sections do not duplicate keys, but the `Vec<(String, String)>` type
/// allows it. We build the map with first-wins semantics.
fn diff_stats(
    a_stats: &[(String, String)],
    b_stats: &[(String, String)],
) -> Vec<AllocatorStatChange> {
    // Build key -> value maps (first-wins for duplicates).
    let mut a_map: HashMap<&str, &str> = HashMap::new();
    for (k, v) in a_stats {
        a_map.entry(k.as_str()).or_insert(v.as_str());
    }
    let mut b_map: HashMap<&str, &str> = HashMap::new();
    for (k, v) in b_stats {
        b_map.entry(k.as_str()).or_insert(v.as_str());
    }

    let mut all_keys: Vec<&str> = a_map
        .keys()
        .chain(b_map.keys())
        .copied()
        .collect::<std::collections::HashSet<_>>()
        .into_iter()
        .collect();
    all_keys.sort_unstable();

    let mut changes = Vec::new();

    for key in all_keys {
        let a_val = a_map.get(key).copied();
        let b_val = b_map.get(key).copied();

        let change = match (a_val, b_val) {
            (Some(av), Some(bv)) => {
                if av == bv {
                    // Unchanged: skip.
                    continue;
                }
                // Both present, values differ. Treat as Numeric only when
                // the WHOLE trimmed string parses as i64 (no unit stripping).
                if let (Ok(ai), Ok(bi)) = (av.trim().parse::<i64>(), bv.trim().parse::<i64>()) {
                    StatChange::Numeric { from: ai, to: bi }
                } else {
                    StatChange::Text {
                        from: av.to_string(),
                        to: bv.to_string(),
                    }
                }
            }
            (None, Some(bv)) => StatChange::Added(bv.to_string()),
            (Some(av), None) => StatChange::Removed(av.to_string()),
            (None, None) => continue,
        };
        changes.push(AllocatorStatChange {
            key: key.to_string(),
            change,
        });
    }

    changes
}

/// Diff two option vecs (Vec<(key, value)>) and return per-key changes.
///
/// Same first-wins semantics as `diff_stats`.
fn diff_options(
    a_opts: &[(String, String)],
    b_opts: &[(String, String)],
) -> Vec<AllocatorOptionChange> {
    let mut a_map: HashMap<&str, &str> = HashMap::new();
    for (k, v) in a_opts {
        a_map.entry(k.as_str()).or_insert(v.as_str());
    }
    let mut b_map: HashMap<&str, &str> = HashMap::new();
    for (k, v) in b_opts {
        b_map.entry(k.as_str()).or_insert(v.as_str());
    }

    let mut all_keys: Vec<&str> = a_map
        .keys()
        .chain(b_map.keys())
        .copied()
        .collect::<std::collections::HashSet<_>>()
        .into_iter()
        .collect();
    all_keys.sort_unstable();

    let mut changes = Vec::new();

    for key in all_keys {
        let a_val = a_map.get(key).copied();
        let b_val = b_map.get(key).copied();

        let change = match (a_val, b_val) {
            (Some(av), Some(bv)) => {
                if av == bv {
                    continue;
                }
                if let (Ok(ai), Ok(bi)) = (av.trim().parse::<i64>(), bv.trim().parse::<i64>()) {
                    StatChange::Numeric { from: ai, to: bi }
                } else {
                    StatChange::Text {
                        from: av.to_string(),
                        to: bv.to_string(),
                    }
                }
            }
            (None, Some(bv)) => StatChange::Added(bv.to_string()),
            (Some(av), None) => StatChange::Removed(av.to_string()),
            (None, None) => continue,
        };
        changes.push(AllocatorOptionChange {
            key: key.to_string(),
            change,
        });
    }

    changes
}

// ---------------------------------------------------------------------------
// Atom-table delta (Axis 3)
// ---------------------------------------------------------------------------

fn compute_atom_table_delta<'a>(a: &CrashDump<'a>, b: &CrashDump<'a>) -> AtomTableDelta {
    let a_set: BTreeSet<rizer_symbols::Atom> = a.atoms.atoms.iter().cloned().collect();
    let b_set: BTreeSet<rizer_symbols::Atom> = b.atoms.atoms.iter().cloned().collect();

    // added = in b but not a; removed = in a but not b.
    let added: Vec<rizer_symbols::Atom> = b_set.difference(&a_set).cloned().collect();
    let removed: Vec<rizer_symbols::Atom> = a_set.difference(&b_set).cloned().collect();

    AtomTableDelta { added, removed }
}

// ---------------------------------------------------------------------------
// Stack-trace deltas (Axis 4)
// ---------------------------------------------------------------------------

/// Normalise a process's stack to a vec of MFA strings.
///
/// Each frame's `mfa` field that is `Some` has its trailing ` + <offset>`
/// stripped by splitting once on `" + "` and taking the head. Frames
/// with `mfa == None` are dropped.
fn normalise_stack(stack: &rizer_crashdump::ProcessStack) -> Vec<String> {
    stack
        .frames
        .iter()
        .filter_map(|f| {
            f.mfa.as_deref().map(|mfa| {
                // Split once on " + " and take the head, trimmed.
                match mfa.split_once(" + ") {
                    Some((head, _)) => head.trim().to_string(),
                    None => mfa.trim().to_string(),
                }
            })
        })
        .collect()
}

fn compute_stack_trace_deltas<'a>(a: &CrashDump<'a>, b: &CrashDump<'a>) -> Vec<StackTraceDelta> {
    // Index each side by pid string.
    let a_map: HashMap<String, &rizer_crashdump::ProcessStack> =
        a.stacks.iter().map(|s| (s.pid.to_string(), s)).collect();
    let b_map: HashMap<String, &rizer_crashdump::ProcessStack> =
        b.stacks.iter().map(|s| (s.pid.to_string(), s)).collect();

    let mut all_pids: Vec<String> = a_map
        .keys()
        .chain(b_map.keys())
        .cloned()
        .collect::<std::collections::HashSet<_>>()
        .into_iter()
        .collect();
    all_pids.sort_unstable();

    let mut deltas: Vec<StackTraceDelta> = Vec::new();

    for pid_str in &all_pids {
        match (a_map.get(pid_str.as_str()), b_map.get(pid_str.as_str())) {
            (Some(a_stack), Some(b_stack)) => {
                let a_frames = normalise_stack(a_stack);
                let b_frames = normalise_stack(b_stack);
                if a_frames != b_frames {
                    deltas.push(StackTraceDelta {
                        pid: b_stack.pid.clone(),
                        change: StackChange::Diverged {
                            from: a_frames,
                            to: b_frames,
                        },
                    });
                }
                // Identical frames -> nothing.
            }
            (None, Some(b_stack)) => {
                let frames = normalise_stack(b_stack);
                deltas.push(StackTraceDelta {
                    pid: b_stack.pid.clone(),
                    change: StackChange::ProcessAdded { frames },
                });
            }
            (Some(a_stack), None) => {
                let frames = normalise_stack(a_stack);
                deltas.push(StackTraceDelta {
                    pid: a_stack.pid.clone(),
                    change: StackChange::ProcessRemoved { frames },
                });
            }
            (None, None) => {}
        }
    }

    deltas
}
