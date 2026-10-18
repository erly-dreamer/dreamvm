//! Fixed-work public API consumer for the per-peer distribution link table.
//!
//! Each process takes one population (0, 1, 8, 64, or 1024) and one workload.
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
const POPULATIONS: [usize; 5] = [0, 1, 8, 64, 1024];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Workload {
    Lookup,
    StableMiddle,
    SwapExit,
    CohortDrain,
}

impl Workload {
    fn parse(value: Option<&str>) -> Self {
        match value {
            Some("lookup") => Self::Lookup,
            Some("stable-middle") => Self::StableMiddle,
            Some("swap-exit") => Self::SwapExit,
            Some("cohort-drain") => Self::CohortDrain,
            Some(other) => panic!(
                "unknown workload {other:?}; use lookup, stable-middle, swap-exit, or cohort-drain"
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

fn run_lookup(domain: &VmIdentityDomain, population: usize, base: u32) -> (Vec<LinkPair>, usize) {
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
    (expected, ROUNDS)
}

fn run_stable_middle(
    domain: &VmIdentityDomain,
    population: usize,
    base: u32,
) -> (Vec<LinkPair>, usize) {
    let (mut table, mut expected, _) = seed_table(domain, population, base);
    let mut removals = 0;

    for _ in 0..ROUNDS {
        if !expected.is_empty() {
            let index = expected.len() / 2;
            let pair = expected.remove(index);
            table.remove(&pair.0, &pair.1);
            assert!(!table.contains(&pair.0, &pair.1), "removed pair is absent");
            table.insert(pair.0.clone(), pair.1.clone());
            expected.push(pair);
            removals += 1;
        }
    }

    assert_eq!(snapshot(&table), expected, "stable removal preserves order");
    (expected, removals)
}

fn run_swap_exit(
    domain: &VmIdentityDomain,
    population: usize,
    base: u32,
) -> (Vec<LinkPair>, usize) {
    let (mut table, mut expected, _) = seed_table(domain, population, base);
    let exit_reason = reason();
    let mut exits = 0;

    for _ in 0..ROUNDS {
        if !expected.is_empty() {
            let index = expected.len() / 2;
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
        }
    }

    assert_eq!(
        snapshot(&table),
        expected,
        "swap exit and reinsertion order"
    );
    (expected, exits)
}

fn run_cohort_drain(
    domain: &VmIdentityDomain,
    population: usize,
    base: u32,
) -> (Vec<LinkPair>, usize) {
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
    (expected, messages_sent)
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
        .expect("pass one fixed population: 0, 1, 8, 64, or 1024")
        .parse::<usize>()
        .expect("population must be an integer");
    assert!(
        POPULATIONS.contains(&population),
        "population must be one of {POPULATIONS:?}"
    );
    let workload = Workload::parse(args.next().as_deref());
    assert!(args.next().is_none(), "unexpected trailing arguments");

    let row = POPULATIONS
        .iter()
        .position(|candidate| *candidate == population)
        .expect("population is fixed");
    let base = 1 + u32::try_from(row).expect("five rows fit u32") * 100_000;
    let domain = VmIdentityDomain::new();
    let (final_pairs, completed) = match workload {
        Workload::Lookup => run_lookup(&domain, population, base),
        Workload::StableMiddle => run_stable_middle(&domain, population, base),
        Workload::SwapExit => run_swap_exit(&domain, population, base),
        Workload::CohortDrain => run_cohort_drain(&domain, population, base),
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
        if population > 2 && matches!(workload, Workload::StableMiddle | Workload::SwapExit) {
            completed
        } else {
            0
        },
        final_table_size,
        digest(final_order.as_bytes()),
        size_of::<DistLinkTable>(),
        size_of::<LinkPair>() * population,
    );
}
