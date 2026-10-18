//! Fixed-work benchmark for the per-connection local-origin monitor table.
//!
//! Each invocation takes one fixed population, creates
//! canonical VM-local references and pids, and seeds the public table. The
//! default `tail` mode performs 4096 fresh insert/hit/remove rounds;
//! `middle-churn` instead removes and reinserts the current expected-order
//! midpoint, exercising non-tail removal for populations with an interior
//! key. The hybrid-only controls cover the 31/32 promotion boundary, a
//! populated burst followed by sustained one-entry lookups, full watcher
//! drain and reuse, a retained-index transition, the legacy 2-to-8 workload,
//! and repeated 2-to-32 conversion. The 31/32 control promotes once and stays
//! indexed after returning to 31 because demotion waits until two entries.
//! The 2-to-8 workload remains as a control but no longer crosses the active
//! promotion threshold. Setup and validation remain in the process that an
//! external counter measures. The final snapshot and watcher drain verify
//! complete entry identity, ownership, target, and order. This measures the
//! table API, not a complete node or network path.

#![allow(missing_docs)]

use std::{collections::VecDeque, mem::size_of};

use dreamvm_distribution::{
    DistLocalMonitorEntry, DistLocalMonitorRecipient, DistLocalMonitorTable,
};
use dreamvm_term::{Pid as DreamPid, Ref as DreamRef, VmIdentityDomain};
use erly_erldist_tokio::MonitorTarget;

const ROUNDS: usize = 4096;
const POPULATIONS: [usize; 10] = [0, 1, 7, 8, 9, 64, 1024, 31, 32, 33];
const HYBRID_CONTROL_BASE: u32 = 500_001;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChurnMode {
    Tail,
    Middle,
    RetainedIndexBoundary,
    PostBurstOne,
    DrainReuse,
    CrossThreshold,
    CrossThreshold32,
}

impl ChurnMode {
    fn label(self) -> &'static str {
        match self {
            Self::Tail => "tail",
            Self::Middle => "middle-churn",
            Self::RetainedIndexBoundary => "retained-index-boundary",
            Self::PostBurstOne => "post-burst-one",
            Self::DrainReuse => "drain-reuse",
            Self::CrossThreshold => "cross-2-to-8-control",
            Self::CrossThreshold32 => "cross-2-to-32",
        }
    }

    fn is_hybrid_control(self) -> bool {
        matches!(
            self,
            Self::RetainedIndexBoundary
                | Self::PostBurstOne
                | Self::DrainReuse
                | Self::CrossThreshold
                | Self::CrossThreshold32
        )
    }
}

fn local_ref(domain: &VmIdentityDomain, id: u32) -> DreamRef {
    const REF_WORD_MASK: u32 = (1 << 18) - 1;
    domain
        .mint_ref([id & REF_WORD_MASK, id >> 18, 0])
        .expect("valid benchmark reference")
}

fn local_pid(domain: &VmIdentityDomain, id: u32) -> DreamPid {
    domain.mint_pid(id, 0).expect("valid benchmark pid")
}

fn monitor_entry(
    ref_: DreamRef,
    process_watcher: &DreamPid,
    channel_watcher: &DreamPid,
    target: &DreamPid,
    channel_owned: bool,
) -> DistLocalMonitorEntry {
    DistLocalMonitorEntry {
        ref_,
        recipient: if channel_owned {
            DistLocalMonitorRecipient::ChannelAlias {
                wire_watcher: channel_watcher.clone(),
            }
        } else {
            DistLocalMonitorRecipient::Process(process_watcher.clone())
        },
        wire_target: MonitorTarget::Pid(target.to_erly()),
    }
}

fn insert_entry(
    table: &mut DistLocalMonitorTable,
    entry: &DistLocalMonitorEntry,
    channel_watcher: &DreamPid,
) {
    match &entry.recipient {
        DistLocalMonitorRecipient::Process(watcher) => table.insert_target(
            entry.ref_.clone(),
            watcher.clone(),
            entry.wire_target.clone(),
        ),
        DistLocalMonitorRecipient::ChannelAlias { .. } => table.insert_channel_target(
            entry.ref_.clone(),
            channel_watcher.clone(),
            entry.wire_target.clone(),
        ),
    }
}

fn remove_entry(
    table: &mut DistLocalMonitorTable,
    entry: &DistLocalMonitorEntry,
) -> Option<DistLocalMonitorEntry> {
    match &entry.recipient {
        DistLocalMonitorRecipient::Process(_) => table.remove_entry(&entry.ref_),
        DistLocalMonitorRecipient::ChannelAlias { .. } => table.remove_channel_entry(&entry.ref_),
    }
}

fn digest(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

struct WorkloadCounts {
    rounds: usize,
    hit_queries: usize,
    absent_contains: usize,
    absent_entry_lookups: usize,
    inserts: usize,
    removals: usize,
    interior_removals: usize,
    earlier_drain_entries: usize,
}

fn finish_row(
    table: &mut DistLocalMonitorTable,
    process_watcher: &DreamPid,
    expected_order: Vec<DistLocalMonitorEntry>,
    population: usize,
    mode: ChurnMode,
    counts: WorkloadCounts,
) {
    let snapshot = table.entries_on_nodedown_borrowed().collect::<Vec<_>>();
    assert_eq!(
        snapshot, expected_order,
        "complete order and custody are stable"
    );

    let expected_drained = expected_order
        .iter()
        .filter_map(|entry| match &entry.recipient {
            DistLocalMonitorRecipient::Process(_) => {
                Some((entry.ref_.clone(), entry.wire_target.clone()))
            }
            DistLocalMonitorRecipient::ChannelAlias { .. } => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(table.drain_by_watcher(process_watcher), expected_drained);
    let remaining = table.entries_on_nodedown_borrowed().collect::<Vec<_>>();
    let expected_remaining = expected_order
        .iter()
        .filter(|entry| {
            matches!(
                &entry.recipient,
                DistLocalMonitorRecipient::ChannelAlias { .. }
            )
        })
        .cloned()
        .collect::<Vec<_>>();
    assert_eq!(remaining, expected_remaining);

    let stable_result = format!("{snapshot:?}{expected_drained:?}{remaining:?}");
    let hypothetical_indexed_ref_key_inline_bytes = if cfg!(feature = "keyed-local-monitors") {
        size_of::<DreamRef>() * snapshot.len()
    } else {
        0
    };
    println!(
        "population={population} mode={} rounds={} workload_hit_queries={} absent_key_contains={} absent_key_entry_lookups={} inserts={} removals={} interior_removals={} drain_count={} remaining={} digest={:016x} table_size_bytes={} logical_entry_bytes={} hypothetical_indexed_ref_key_inline_bytes={}",
        mode.label(),
        counts.rounds,
        counts.hit_queries,
        counts.absent_contains,
        counts.absent_entry_lookups,
        counts.inserts,
        counts.removals,
        counts.interior_removals,
        counts.earlier_drain_entries + expected_drained.len(),
        remaining.len(),
        digest(stable_result.as_bytes()),
        size_of::<DistLocalMonitorTable>(),
        size_of::<DistLocalMonitorEntry>() * snapshot.len(),
        hypothetical_indexed_ref_key_inline_bytes,
    );
}

fn record_insert(
    table: &mut DistLocalMonitorTable,
    expected_order: &mut VecDeque<DistLocalMonitorEntry>,
    entry: &DistLocalMonitorEntry,
    channel_watcher: &DreamPid,
) {
    insert_entry(table, entry, channel_watcher);
    expected_order.retain(|existing| existing.ref_ != entry.ref_);
    expected_order.push_back(entry.clone());
    assert_eq!(table.entry(&entry.ref_), Some(entry));
}

fn record_remove(
    table: &mut DistLocalMonitorTable,
    expected_order: &mut VecDeque<DistLocalMonitorEntry>,
    entry: &DistLocalMonitorEntry,
) -> usize {
    let index = expected_order
        .iter()
        .position(|expected| expected.ref_ == entry.ref_)
        .expect("the expected entry is present");
    let removed = remove_entry(table, entry).expect("the selected table entry is present");
    assert_eq!(&removed, entry, "removal returns the exact entry");
    assert!(!table.contains(&entry.ref_));
    let removed_expected = expected_order
        .remove(index)
        .expect("the selected expected entry is present");
    assert_eq!(&removed_expected, entry);
    index
}

fn run_hybrid_control(domain: &VmIdentityDomain, population: usize, mode: ChurnMode) {
    let base = HYBRID_CONTROL_BASE;
    let process_watcher = local_pid(domain, base);
    let channel_watcher = local_pid(domain, base + 1);
    let all_process_owned = mode == ChurnMode::DrainReuse;
    let seeded = (0..population)
        .map(|index| {
            let index = u32::try_from(index).expect("population fits u32");
            let ref_ = local_ref(domain, base + 2 + index);
            let target = local_pid(domain, base + 10_000 + index);
            monitor_entry(
                ref_,
                &process_watcher,
                &channel_watcher,
                &target,
                !all_process_owned && index % 2 == 1,
            )
        })
        .collect::<Vec<_>>();
    let absent_ref = local_ref(domain, base + 60_000);
    let mut table = DistLocalMonitorTable::new();
    for entry in &seeded {
        insert_entry(&mut table, entry, &channel_watcher);
    }
    let mut expected_order = VecDeque::from(seeded.clone());
    let mut counts = WorkloadCounts {
        rounds: ROUNDS,
        hit_queries: 0,
        absent_contains: 0,
        absent_entry_lookups: 0,
        inserts: 0,
        removals: 0,
        interior_removals: 0,
        earlier_drain_entries: 0,
    };

    match mode {
        ChurnMode::RetainedIndexBoundary => {
            assert_eq!(
                population, 31,
                "retained-index control starts immediately below 32"
            );
            let first_extra = monitor_entry(
                local_ref(domain, base + 20_000),
                &process_watcher,
                &channel_watcher,
                &local_pid(domain, base + 30_000),
                false,
            );
            let second_extra = monitor_entry(
                local_ref(domain, base + 20_001),
                &process_watcher,
                &channel_watcher,
                &local_pid(domain, base + 30_001),
                true,
            );
            record_insert(
                &mut table,
                &mut expected_order,
                &first_extra,
                &channel_watcher,
            );
            counts.inserts += 1;
            assert_eq!(table.len(), 32);
            record_insert(
                &mut table,
                &mut expected_order,
                &second_extra,
                &channel_watcher,
            );
            counts.inserts += 1;
            assert_eq!(table.len(), 33);
            record_remove(&mut table, &mut expected_order, &second_extra);
            counts.removals += 1;
            assert_eq!(table.len(), 32);
            record_remove(&mut table, &mut expected_order, &first_extra);
            counts.removals += 1;
            assert_eq!(table.len(), 31);

            for _ in 0..ROUNDS {
                assert!(!table.contains(&absent_ref));
                assert!(table.entry(&absent_ref).is_none());
                counts.absent_contains += 1;
                counts.absent_entry_lookups += 1;
                record_insert(
                    &mut table,
                    &mut expected_order,
                    &first_extra,
                    &channel_watcher,
                );
                counts.inserts += 1;
                counts.hit_queries += 1;
                assert_eq!(table.len(), 32);
                record_remove(&mut table, &mut expected_order, &first_extra);
                counts.removals += 1;
                assert_eq!(table.len(), 31);
            }
        }
        ChurnMode::PostBurstOne => {
            assert_eq!(population, 64, "post-burst control starts populated");
            while expected_order.len() > 1 {
                let before_len = expected_order.len();
                let index = before_len / 2;
                counts.interior_removals += usize::from(index > 0 && index + 1 < before_len);
                let selected = expected_order[index].clone();
                record_remove(&mut table, &mut expected_order, &selected);
                counts.removals += 1;
            }
            let lone = expected_order
                .front()
                .expect("the post-burst table retains one entry")
                .clone();
            for round in 0..ROUNDS {
                assert!(!table.contains(&absent_ref));
                assert!(table.entry(&absent_ref).is_none());
                counts.absent_contains += 1;
                counts.absent_entry_lookups += 1;
                assert!(table.contains(&lone.ref_));
                assert_eq!(table.entry(&lone.ref_), Some(&lone));
                counts.hit_queries += 2;
                if round % 2 == 0 {
                    record_insert(&mut table, &mut expected_order, &lone, &channel_watcher);
                    counts.inserts += 1;
                }
            }
        }
        ChurnMode::DrainReuse => {
            assert_eq!(population, 64, "drain/reuse control starts populated");
            let before_drain = expected_order
                .iter()
                .map(|entry| (entry.ref_.clone(), entry.wire_target.clone()))
                .collect::<Vec<_>>();
            assert_eq!(table.drain_by_watcher(&process_watcher), before_drain);
            counts.earlier_drain_entries += before_drain.len();
            expected_order.clear();
            assert!(table.is_empty());
            assert!(table.entries_on_nodedown_borrowed().next().is_none());
            counts.removals += population;

            let reusable = seeded
                .first()
                .expect("drain/reuse starts with entries")
                .clone();
            for _ in 0..ROUNDS {
                assert!(!table.contains(&absent_ref));
                assert!(table.entry(&absent_ref).is_none());
                counts.absent_contains += 1;
                counts.absent_entry_lookups += 1;
                record_insert(&mut table, &mut expected_order, &reusable, &channel_watcher);
                counts.inserts += 1;
                counts.hit_queries += 1;
                record_remove(&mut table, &mut expected_order, &reusable);
                counts.removals += 1;
                assert!(table.is_empty());
            }
        }
        ChurnMode::CrossThreshold => {
            assert_eq!(population, 2, "2-to-8 control starts at demotion bound");
            let crossing_count = 6;
            let crossing_entries = (0..crossing_count)
                .map(|index| {
                    let index = u32::try_from(index).expect("fixed cohort fits u32");
                    monitor_entry(
                        local_ref(domain, base + 20_000 + index),
                        &process_watcher,
                        &channel_watcher,
                        &local_pid(domain, base + 30_000 + index),
                        index % 2 == 1,
                    )
                })
                .collect::<Vec<_>>();
            for _ in 0..ROUNDS {
                assert!(!table.contains(&absent_ref));
                counts.absent_contains += 1;
                for entry in &crossing_entries {
                    record_insert(&mut table, &mut expected_order, entry, &channel_watcher);
                    counts.inserts += 1;
                    counts.hit_queries += 1;
                }
                assert_eq!(table.len(), population + crossing_count);
                for entry in &crossing_entries {
                    let before_len = expected_order.len();
                    let index = record_remove(&mut table, &mut expected_order, entry);
                    counts.removals += 1;
                    counts.interior_removals += usize::from(index > 0 && index + 1 < before_len);
                }
                assert_eq!(table.len(), 2);
            }
        }
        ChurnMode::CrossThreshold32 => {
            assert_eq!(population, 2, "2-to-32 control starts at demotion bound");
            let crossing_entries = (0..30)
                .map(|index| {
                    let index = u32::try_from(index).expect("30 entries fit u32");
                    monitor_entry(
                        local_ref(domain, base + 20_000 + index),
                        &process_watcher,
                        &channel_watcher,
                        &local_pid(domain, base + 30_000 + index),
                        index % 2 == 1,
                    )
                })
                .collect::<Vec<_>>();
            for _ in 0..ROUNDS {
                assert!(!table.contains(&absent_ref));
                counts.absent_contains += 1;
                for entry in &crossing_entries {
                    record_insert(&mut table, &mut expected_order, entry, &channel_watcher);
                    counts.inserts += 1;
                    counts.hit_queries += 1;
                }
                assert_eq!(table.len(), 32);
                for entry in &crossing_entries {
                    let before_len = expected_order.len();
                    let index = record_remove(&mut table, &mut expected_order, entry);
                    counts.removals += 1;
                    counts.interior_removals += usize::from(index > 0 && index + 1 < before_len);
                }
                assert_eq!(table.len(), 2);
            }
        }
        ChurnMode::Tail | ChurnMode::Middle => unreachable!("legacy rows use run_row"),
    }

    finish_row(
        &mut table,
        &process_watcher,
        expected_order.into_iter().collect(),
        population,
        mode,
        counts,
    );
}

fn run_row(domain: &VmIdentityDomain, population: usize, mode: ChurnMode) {
    if mode.is_hybrid_control() {
        run_hybrid_control(domain, population, mode);
        return;
    }
    let row = POPULATIONS
        .iter()
        .position(|candidate| *candidate == population)
        .expect("population is one of the fixed rows");
    let base = 1 + u32::try_from(row).expect("fixed row index fits u32") * 100_000;
    let process_watcher = local_pid(domain, base);
    let channel_watcher = local_pid(domain, base + 1);

    let seeded: Vec<_> = (0..population)
        .map(|index| {
            let index = u32::try_from(index).expect("population fits u32");
            let ref_ = local_ref(domain, base + 2 + index);
            let target = local_pid(domain, base + 10_000 + index);
            monitor_entry(
                ref_,
                &process_watcher,
                &channel_watcher,
                &target,
                index % 2 == 1,
            )
        })
        .collect();

    let operation_entries: Vec<_> = if mode == ChurnMode::Tail || population == 0 {
        (0..ROUNDS)
            .map(|round| {
                let round = u32::try_from(round).expect("fixed rounds fit u32");
                let ref_ = local_ref(domain, base + 20_000 + round);
                let target = local_pid(domain, base + 30_000 + round);
                monitor_entry(
                    ref_,
                    &process_watcher,
                    &channel_watcher,
                    &target,
                    round % 2 == 1,
                )
            })
            .collect()
    } else {
        Vec::new()
    };
    let absent_ref = local_ref(domain, base + 60_000);

    let mut table = DistLocalMonitorTable::new();
    for entry in &seeded {
        insert_entry(&mut table, entry, &channel_watcher);
    }

    let mut expected_order = if mode == ChurnMode::Middle {
        VecDeque::from(seeded.clone())
    } else {
        VecDeque::new()
    };
    let mut interior_removals = 0_usize;

    for round in 0..ROUNDS {
        assert!(!table.contains(&absent_ref));
        assert!(table.entry(&absent_ref).is_none());

        if mode == ChurnMode::Middle && !expected_order.is_empty() {
            let selected_index = expected_order.len() / 2;
            if selected_index > 0 && selected_index + 1 < expected_order.len() {
                interior_removals += 1;
            }
            let selected = expected_order[selected_index].clone();
            let removed = remove_entry(&mut table, &selected).expect("selected entry is present");
            assert_eq!(removed, selected, "removal returns exact selected entry");
            assert!(!table.contains(&selected.ref_));
            assert!(table.entry(&selected.ref_).is_none());
            let expected_removed = expected_order
                .remove(selected_index)
                .expect("the selected expected entry is present");
            assert_eq!(expected_removed, selected);
            insert_entry(&mut table, &selected, &channel_watcher);
            expected_order.push_back(selected.clone());
            assert_eq!(table.entry(&selected.ref_), Some(&selected));
        } else {
            let entry = &operation_entries[round];
            insert_entry(&mut table, entry, &channel_watcher);
            let hit = if seeded.is_empty() {
                &entry.ref_
            } else {
                &seeded[round % seeded.len()].ref_
            };
            assert!(table.entry(hit).is_some());

            let removed = if round % 2 == 1 {
                table.remove_channel_entry(&entry.ref_)
            } else {
                table.remove_entry(&entry.ref_)
            }
            .expect("the just-inserted entry is present");
            assert_eq!(&removed, entry);
            assert!(!table.contains(&entry.ref_));
        }
    }

    let expected_order = match mode {
        ChurnMode::Tail => seeded,
        ChurnMode::Middle => expected_order.into_iter().collect::<Vec<_>>(),
        ChurnMode::RetainedIndexBoundary
        | ChurnMode::PostBurstOne
        | ChurnMode::DrainReuse
        | ChurnMode::CrossThreshold
        | ChurnMode::CrossThreshold32 => unreachable!("hybrid controls use run_hybrid_control"),
    };
    finish_row(
        &mut table,
        &process_watcher,
        expected_order,
        population,
        mode,
        WorkloadCounts {
            rounds: ROUNDS,
            hit_queries: ROUNDS,
            absent_contains: ROUNDS,
            absent_entry_lookups: ROUNDS,
            inserts: ROUNDS,
            removals: ROUNDS,
            interior_removals,
            earlier_drain_entries: 0,
        },
    );
}

fn main() {
    let domain = VmIdentityDomain::new();
    let mut args = std::env::args().skip(1);
    let population = args
        .next()
        .expect("pass a population supported by the selected workload mode")
        .parse::<usize>()
        .expect("population must be an integer");
    let mode = match args.next().as_deref() {
        None | Some("tail") => ChurnMode::Tail,
        Some("middle-churn") => ChurnMode::Middle,
        Some("retained-index-boundary") => ChurnMode::RetainedIndexBoundary,
        Some("post-burst-one") => ChurnMode::PostBurstOne,
        Some("drain-reuse") => ChurnMode::DrainReuse,
        Some("cross-2-to-8-control" | "cross-threshold") => ChurnMode::CrossThreshold,
        Some("cross-threshold-32") => ChurnMode::CrossThreshold32,
        Some(other) => panic!(
            "unknown churn mode {other:?}; use tail, middle-churn, retained-index-boundary, post-burst-one, drain-reuse, cross-2-to-8-control, or cross-threshold-32"
        ),
    };
    assert!(
        args.next().is_none(),
        "pass a population and an optional churn mode"
    );
    let valid_population = match mode {
        ChurnMode::Tail | ChurnMode::Middle => POPULATIONS.contains(&population),
        ChurnMode::RetainedIndexBoundary => population == 31,
        ChurnMode::PostBurstOne | ChurnMode::DrainReuse => population == 64,
        ChurnMode::CrossThreshold | ChurnMode::CrossThreshold32 => population == 2,
    };
    assert!(
        valid_population,
        "population does not match the fixed workload mode"
    );
    run_row(&domain, population, mode);
}
