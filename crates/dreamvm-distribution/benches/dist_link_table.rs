//! Fixed-work public API consumer for the per-peer distribution link table.
//!
//! Each process takes one population and one workload.
//! The complete command includes VM identity setup, table seeding, operation
//! validation, and the final order checks. It measures the table consumer, not
//! a complete distribution-node or network path.

#![allow(missing_docs)]

use std::{mem::size_of, str::FromStr};

use dreamvm_distribution::DistLinkTable;
use dreamvm_term::{Pid as DreamPid, VmIdentityDomain};
use erly_erldist_tokio::DistMessage;
use erly_etf::Term as EtfTerm;
use erly_symbols::{Atom as ErlAtom, Pid as ErlPid};

const ROUNDS: usize = 4096;
// Append new populations so the original five row IDs and identity ranges stay stable.
const POPULATIONS: [usize; 9] = [0, 1, 8, 64, 1024, 31, 32, 33, 2];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Workload {
    Lookup,
    StableMiddle,
    SwapExit,
    CohortDrain,
    RetainedIndexed31,
    ThresholdCross,
    PostBurstOne,
    DrainReuse,
}

impl Workload {
    fn parse(value: Option<&str>) -> Self {
        match value {
            Some("lookup") => Self::Lookup,
            Some("stable-middle") => Self::StableMiddle,
            Some("swap-exit") => Self::SwapExit,
            Some("cohort-drain") => Self::CohortDrain,
            Some("retained-index-31") => Self::RetainedIndexed31,
            Some("threshold-cross") => Self::ThresholdCross,
            Some("post-burst-one") => Self::PostBurstOne,
            Some("drain-reuse") => Self::DrainReuse,
            Some(other) => panic!(
                "unknown workload {other:?}; use lookup, stable-middle, swap-exit, cohort-drain, retained-index-31, threshold-cross, post-burst-one, or drain-reuse"
            ),
            None => Self::Lookup,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Lookup => "lookup",
            Self::StableMiddle => "stable-middle",
            Self::SwapExit => "swap-exit",
            Self::CohortDrain => "cohort-drain",
            Self::RetainedIndexed31 => "retained-index-31",
            Self::ThresholdCross => "threshold-cross",
            Self::PostBurstOne => "post-burst-one",
            Self::DrainReuse => "drain-reuse",
        }
    }
}

type LinkPair = (DreamPid, ErlPid);

fn remote_pid(id: u32) -> ErlPid {
    ErlPid::new(
        ErlAtom::from_str("peer@host").expect("valid peer node"),
        id,
        0,
        0,
    )
}

fn local_pid(domain: &VmIdentityDomain, id: u32) -> DreamPid {
    domain.mint_pid(id, 0).expect("benchmark pid is in range")
}

fn seed_table(
    domain: &VmIdentityDomain,
    population: usize,
    base: u32,
) -> (DistLinkTable, Vec<LinkPair>, Vec<DreamPid>) {
    let owners = (0..4)
        .map(|index| local_pid(domain, base + 1 + index))
        .collect::<Vec<_>>();
    let mut table = DistLinkTable::new();
    let mut expected = Vec::with_capacity(population);
    for index in 0..population {
        let remote_index = u32::try_from(index).expect("fixed population fits u32");
        let pair = (
            owners[index % owners.len()].clone(),
            remote_pid(base + 10_000 + remote_index),
        );
        table.insert(pair.0.clone(), pair.1.clone());
        expected.push(pair);
    }
    (table, expected, owners)
}

fn snapshot(table: &DistLinkTable) -> Vec<LinkPair> {
    table
        .links_on_nodedown_borrowed()
        .map(|(local, remote)| (local.clone(), remote.clone()))
        .collect()
}

fn reason() -> EtfTerm {
    EtfTerm::Atom(ErlAtom::from_str("normal").expect("valid reason atom"))
}

fn assert_exit_messages(
    messages: &[DistMessage],
    expected: &[LinkPair],
    expected_reason: &EtfTerm,
    why: &str,
) {
    assert_eq!(messages.len(), expected.len(), "{why}: message count");
    for (message, (local, remote)) in messages.iter().zip(expected) {
        match message {
            DistMessage::Exit {
                from,
                to,
                reason: actual,
                ..
            } => {
                assert_eq!(from, &local.to_erly(), "{why}: local pid");
                assert_eq!(to, remote, "{why}: remote pid");
                assert_eq!(actual, expected_reason, "{why}: exit reason");
            }
            other => panic!("{why}: expected a plain exit, got {other:?}"),
        }
    }
}

fn run_lookup(
    domain: &VmIdentityDomain,
    population: usize,
    base: u32,
) -> (Vec<LinkPair>, usize, usize) {
    let (mut table, expected, _) = seed_table(domain, population, base);
    let hit = expected.get(population / 2).cloned();
    let absent = (local_pid(domain, base + 80_000), remote_pid(base + 90_000));
    let transient = (local_pid(domain, base + 80_001), remote_pid(base + 90_001));

    for _ in 0..ROUNDS {
        if let Some((local, remote)) = &hit {
            assert!(table.contains(local, remote), "seeded pair is found");
            table.insert(local.clone(), remote.clone());
            assert_eq!(table.len(), population, "duplicate insert is idempotent");
        }
        assert!(
            !table.contains(&absent.0, &absent.1),
            "absent pair stays absent"
        );
        table.insert(transient.0.clone(), transient.1.clone());
        assert!(table.contains(&transient.0, &transient.1));
        table.remove(&transient.0, &transient.1);
        assert!(!table.contains(&transient.0, &transient.1));
    }

    assert_eq!(
        snapshot(&table),
        expected,
        "lookup leaves complete order intact"
    );
    (expected, ROUNDS, 0)
}

fn run_stable_middle(
    domain: &VmIdentityDomain,
    population: usize,
    base: u32,
) -> (Vec<LinkPair>, usize, usize) {
    let (mut table, mut expected, _) = seed_table(domain, population, base);
    let mut removals = 0;
    let mut interior_removals = 0;

    for _ in 0..ROUNDS {
        if !expected.is_empty() {
            let index = expected.len() / 2;
            let old_len = expected.len();
            let pair = expected.remove(index);
            table.remove(&pair.0, &pair.1);
            assert!(!table.contains(&pair.0, &pair.1), "removed pair is absent");
            table.insert(pair.0.clone(), pair.1.clone());
            expected.push(pair);
            removals += 1;
            interior_removals += usize::from(index + 1 < old_len);
        }
    }

    assert_eq!(snapshot(&table), expected, "stable removal preserves order");
    (expected, removals, interior_removals)
}

fn run_swap_exit(
    domain: &VmIdentityDomain,
    population: usize,
    base: u32,
) -> (Vec<LinkPair>, usize, usize) {
    let (mut table, mut expected, _) = seed_table(domain, population, base);
    let exit_reason = reason();
    let mut exits = 0;
    let mut interior_removals = 0;

    for _ in 0..ROUNDS {
        if !expected.is_empty() {
            let index = expected.len() / 2;
            let old_len = expected.len();
            let pair = expected[index].clone();
            let message = table
                .take_exit(&pair.0, &pair.1, exit_reason.clone(), false)
                .expect("selected pair has an exit");
            assert_exit_messages(
                &[message],
                std::slice::from_ref(&pair),
                &exit_reason,
                "take_exit",
            );

            let last = expected.pop().expect("selected pair exists");
            if index < expected.len() {
                expected[index] = last;
            }
            table.insert(pair.0.clone(), pair.1.clone());
            expected.push(pair);
            exits += 1;
            interior_removals += usize::from(index + 1 < old_len);
        }
    }

    assert_eq!(
        snapshot(&table),
        expected,
        "swap exit and reinsertion order"
    );
    (expected, exits, interior_removals)
}

fn run_cohort_drain(
    domain: &VmIdentityDomain,
    population: usize,
    base: u32,
) -> (Vec<LinkPair>, usize, usize) {
    let (mut table, mut expected, owners) = seed_table(domain, population, base);
    let exit_reason = reason();
    let mut messages_sent = 0;

    for owner in owners {
        let cohort = expected
            .iter()
            .filter(|(local, _)| local == &owner)
            .cloned()
            .collect::<Vec<_>>();
        let messages = table.links_to_notify(&owner, &exit_reason, false, None);
        assert_exit_messages(&messages, &cohort, &exit_reason, "local exit cohort");
        table.remove_local(&owner);
        expected.retain(|(local, _)| local != &owner);
        assert_eq!(snapshot(&table), expected, "local exit retains peer order");
        messages_sent += messages.len();
    }

    assert!(table.is_empty(), "all owner cohorts are drained");
    (expected, messages_sent, 0)
}

fn run_retained_index_31(domain: &VmIdentityDomain, base: u32) -> (Vec<LinkPair>, usize, usize) {
    let (mut table, mut expected, _) = seed_table(domain, 32, base);
    let removed_index = expected.len() / 2;
    let removed = expected.remove(removed_index);
    table.remove(&removed.0, &removed.1);
    assert!(!table.contains(&removed.0, &removed.1));
    assert_eq!(table.len(), 31);

    let hit = expected[expected.len() / 2].clone();
    let absent = (local_pid(domain, base + 80_000), remote_pid(base + 90_000));
    for _ in 0..ROUNDS {
        assert!(table.contains(&hit.0, &hit.1));
        assert!(!table.contains(&absent.0, &absent.1));
    }
    assert_eq!(
        snapshot(&table),
        expected,
        "31-entry indexed state preserves order"
    );
    (expected, ROUNDS, 1)
}

fn run_threshold_cross(domain: &VmIdentityDomain, base: u32) -> (Vec<LinkPair>, usize, usize) {
    let (mut table, mut expected, _) = seed_table(domain, 2, base);
    let initial = expected.clone();
    let spares = (0..30)
        .map(|index| {
            let index = u32::try_from(index).expect("30 spare pairs fit u32");
            (
                local_pid(domain, base + 20_000 + index),
                remote_pid(base + 40_000 + index),
            )
        })
        .collect::<Vec<_>>();
    let mut interior_removals = 0;

    for _ in 0..ROUNDS {
        for pair in &spares {
            table.insert(pair.0.clone(), pair.1.clone());
            expected.push(pair.clone());
        }
        assert_eq!(table.len(), 32, "each cycle reaches the promotion boundary");
        assert_eq!(snapshot(&table), expected, "promotion keeps pair order");

        while expected.len() > 2 {
            // Keep the two original pairs at the front; remove only a spare.
            let index = 2 + (expected.len() - 3) / 2;
            let old_len = expected.len();
            let pair = expected.remove(index);
            table.remove(&pair.0, &pair.1);
            assert!(!table.contains(&pair.0, &pair.1));
            interior_removals += usize::from(index + 1 < old_len);
        }
        assert_eq!(
            snapshot(&table),
            initial,
            "demotion keeps the two survivors"
        );
    }
    assert_eq!(interior_removals, 29 * ROUNDS);

    (expected, ROUNDS, interior_removals)
}

fn run_post_burst_one(domain: &VmIdentityDomain, base: u32) -> (Vec<LinkPair>, usize, usize) {
    let (mut table, mut expected, _) = seed_table(domain, 64, base);
    let mut interior_removals = 0;

    while expected.len() > 1 {
        let index = expected.len() / 2;
        let old_len = expected.len();
        let pair = expected.remove(index);
        table.remove(&pair.0, &pair.1);
        assert!(!table.contains(&pair.0, &pair.1));
        interior_removals += usize::from(index + 1 < old_len);
    }
    assert_eq!(interior_removals, 62);
    assert_eq!(table.len(), 1, "the burst retires to a one-pair table");

    let hit = expected[0].clone();
    let absent = (local_pid(domain, base + 80_000), remote_pid(base + 90_000));
    for _ in 0..ROUNDS {
        assert!(table.contains(&hit.0, &hit.1));
        assert!(!table.contains(&absent.0, &absent.1));
    }
    assert_eq!(snapshot(&table), expected, "post-burst order remains exact");
    (expected, ROUNDS, interior_removals)
}

fn run_drain_reuse(domain: &VmIdentityDomain, base: u32) -> (Vec<LinkPair>, usize, usize) {
    let (mut table, mut expected, owners) = seed_table(domain, 64, base);
    let exit_reason = reason();
    let mut messages_sent = 0;

    for owner in owners {
        let cohort = expected
            .iter()
            .filter(|(local, _)| local == &owner)
            .cloned()
            .collect::<Vec<_>>();
        let messages = table.links_to_notify(&owner, &exit_reason, false, None);
        assert_exit_messages(&messages, &cohort, &exit_reason, "drain-reuse cohort");
        table.remove_local(&owner);
        expected.retain(|(local, _)| local != &owner);
        assert_eq!(snapshot(&table), expected, "cohort drain preserves order");
        messages_sent += messages.len();
    }
    assert_eq!(messages_sent, 64);
    assert!(table.is_empty(), "the initial owner drain reaches empty");

    let transient = (local_pid(domain, base + 80_000), remote_pid(base + 90_000));
    for _ in 0..ROUNDS {
        table.insert(transient.0.clone(), transient.1.clone());
        assert_eq!(table.len(), 1);
        assert!(table.contains(&transient.0, &transient.1));
        table.remove(&transient.0, &transient.1);
        assert!(!table.contains(&transient.0, &transient.1));
        assert!(table.is_empty());
    }
    assert!(snapshot(&table).is_empty(), "empty reuse ends empty");
    (expected, ROUNDS, 0)
}

fn digest(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

fn main() {
    let mut args = std::env::args().skip(1);
    let population = args
        .next()
        .expect("pass one fixed population from the listed population set")
        .parse::<usize>()
        .expect("population must be an integer");
    assert!(
        POPULATIONS.contains(&population),
        "population must be one of {POPULATIONS:?}"
    );
    let workload = Workload::parse(args.next().as_deref());
    assert!(args.next().is_none(), "unexpected trailing arguments");
    match workload {
        Workload::RetainedIndexed31 => assert_eq!(population, 32),
        Workload::ThresholdCross => assert_eq!(population, 2),
        Workload::PostBurstOne | Workload::DrainReuse => assert_eq!(population, 64),
        Workload::Lookup | Workload::StableMiddle | Workload::SwapExit | Workload::CohortDrain => {}
    }

    let row = POPULATIONS
        .iter()
        .position(|candidate| *candidate == population)
        .expect("population is fixed");
    let base = 1 + u32::try_from(row).expect("population rows fit u32") * 100_000;
    let domain = VmIdentityDomain::new();
    let (final_pairs, completed, interior_removals) = match workload {
        Workload::Lookup => run_lookup(&domain, population, base),
        Workload::StableMiddle => run_stable_middle(&domain, population, base),
        Workload::SwapExit => run_swap_exit(&domain, population, base),
        Workload::CohortDrain => run_cohort_drain(&domain, population, base),
        Workload::RetainedIndexed31 => run_retained_index_31(&domain, base),
        Workload::ThresholdCross => run_threshold_cross(&domain, base),
        Workload::PostBurstOne => run_post_burst_one(&domain, base),
        Workload::DrainReuse => run_drain_reuse(&domain, base),
    };
    let final_table_size = if workload == Workload::CohortDrain {
        0
    } else {
        final_pairs.len()
    };
    let final_order = format!("{final_pairs:?}");
    println!(
        concat!(
            "feature={} population={} workload={} rounds={} ",
            "completed={} interior_removals={} final_table_size={} ",
            "final_order_digest={:016x} table_size_bytes={} logical_pair_bytes={}"
        ),
        if cfg!(feature = "indexed-dist-links") {
            "indexed-dist-links"
        } else {
            "vec"
        },
        population,
        workload.label(),
        if workload == Workload::CohortDrain {
            1
        } else {
            ROUNDS
        },
        completed,
        interior_removals,
        final_table_size,
        digest(final_order.as_bytes()),
        size_of::<DistLinkTable>(),
        size_of::<LinkPair>() * population,
    );
}
