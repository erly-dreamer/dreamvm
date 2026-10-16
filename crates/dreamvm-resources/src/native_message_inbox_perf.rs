//! Owning native-message partition qualification, with actual message carriers.
use super::*;
use crate::{SelectedMessageFrom, StagedToken};
use dreamvm_term::{OwnedTerm, VmIdentityDomain};
use std::hint::black_box;
use std::sync::Barrier;

fn message(index: usize) -> OwnedMessageEnvelope {
    OwnedMessageEnvelope::new(
        OwnedTerm::portable_small(index as i64).unwrap(),
        StagedToken::Preserve,
        false,
        SelectedMessageFrom::Atom(Atom::known("system")),
    )
}

fn populate(
    inbox: &NativeMessageInbox,
    lane: &str,
    depth: usize,
    selected: usize,
    pid: &Pid,
    other: &Pid,
) {
    for index in 0..depth {
        if lane == "pid" {
            inbox.push(
                if index < selected {
                    pid.clone()
                } else {
                    other.clone()
                },
                message(index),
            );
        } else {
            inbox.push_registered(
                Atom::known(if index < selected { "server" } else { "other" }),
                message(index),
            );
        }
    }
}

fn scan(inbox: &NativeMessageInbox, lane: &str, pid: &Pid, expected: usize) -> usize {
    if lane == "pid" {
        let taken = inbox.drain_where(|to| (to == pid).into());
        assert_eq!(taken.len(), expected);
        for entry in taken {
            assert_eq!(&entry.to, pid);
            inbox.push(entry.to, entry.message);
        }
    } else {
        let taken = inbox.drain_registered_where(|to| to.as_str() == "server");
        assert_eq!(taken.len(), expected);
        for entry in taken {
            assert_eq!(entry.to.as_str(), "server");
            inbox.push_registered(entry.to, entry.message);
        }
    }
    expected
}

fn ids(inbox: &NativeMessageInbox, lane: &str) -> Vec<i64> {
    if lane == "pid" {
        inbox
            .buf
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .map(|e| e.message.payload().as_portable_small().unwrap())
            .collect()
    } else {
        inbox
            .registered
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .map(|e| e.message.payload().as_portable_small().unwrap())
            .collect()
    }
}

fn pin(cpu: usize) {
    assert!(cpu < rustix::thread::CpuSet::MAX_CPU);
    let mut set = rustix::thread::CpuSet::new();
    set.set(cpu);
    rustix::thread::sched_setaffinity(None, &set).unwrap();
    assert!(rustix::thread::sched_getaffinity(None).unwrap().is_set(cpu));
}

#[test]
#[ignore = "fixed-work default-release native inbox partition qualification"]
fn fixed_work() {
    let lane = std::env::var("DREAM_NATIVE_INBOX_LANE").unwrap();
    let case = std::env::var("DREAM_NATIVE_INBOX_CASE").unwrap();
    let depth: usize = std::env::var("DREAM_NATIVE_INBOX_DEPTH")
        .unwrap()
        .parse()
        .unwrap();
    let iterations: usize = std::env::var("DREAM_NATIVE_INBOX_ITERS")
        .unwrap()
        .parse()
        .unwrap();
    let threads: usize = std::env::var("DREAM_NATIVE_INBOX_THREADS")
        .unwrap()
        .parse()
        .unwrap();
    let cpus: Vec<usize> = std::env::var("DREAM_NATIVE_INBOX_CPUS")
        .unwrap()
        .split(',')
        .map(|v| v.parse().unwrap())
        .collect();
    assert!(matches!(lane.as_str(), "pid" | "registered"));
    assert!(matches!(case.as_str(), "none" | "mixed" | "all" | "shared"));
    assert!(depth > 0 && iterations > 0 && matches!(threads, 1 | 4));
    assert_eq!(cpus.len(), threads);
    assert!(
        cpus.iter()
            .enumerate()
            .all(|(i, cpu)| !cpus[..i].contains(cpu))
    );
    let selected = match case.as_str() {
        "none" | "shared" => 0,
        "mixed" => depth.div_ceil(2),
        "all" => depth,
        _ => unreachable!(),
    };
    let domain = VmIdentityDomain::new();
    let pid = domain.mint_pid(1, 0).unwrap();
    let other = domain.mint_pid(2, 0).unwrap();
    let shared = NativeMessageInbox::new();
    if case == "shared" {
        populate(&shared, &lane, depth, 0, &pid, &other);
    }
    let barrier = Barrier::new(threads);
    std::thread::scope(|scope| {
        let mut workers = Vec::new();
        for &cpu in &cpus {
            let lane = &lane;
            let case = &case;
            let barrier = &barrier;
            let shared = &shared;
            let pid = &pid;
            let other = &other;
            workers.push(scope.spawn(move || {
                pin(cpu);
                let local = NativeMessageInbox::new();
                let inbox = if case == "shared" { shared } else { &local };
                if case != "shared" {
                    populate(inbox, lane, depth, selected, pid, other);
                }
                barrier.wait();
                let mut digest = 0;
                for _ in 0..iterations {
                    digest += black_box(scan(inbox, lane, pid, selected)) + depth;
                }
                let expected: Vec<i64> = (selected..depth)
                    .chain(0..selected)
                    .map(|i| i as i64)
                    .collect();
                assert_eq!(ids(inbox, lane), expected);
                digest
            }));
        }
        let digest: usize = workers.into_iter().map(|w| w.join().unwrap()).sum();
        assert_eq!(digest, (depth + selected) * iterations * threads);
        println!(
            "lane={lane} case={case} depth={depth} threads={threads} iterations={iterations} work_digest={digest}"
        );
    });
}

#[test]
fn selective_drains_preserve_fifo_and_predicate_panic_custody() {
    let domain = VmIdentityDomain::new();
    let pid = domain.mint_pid(1, 0).unwrap();
    let other = domain.mint_pid(2, 0).unwrap();
    for lane in ["pid", "registered"] {
        for selected in [0, 4, 8] {
            let inbox = NativeMessageInbox::new();
            populate(&inbox, lane, 8, selected, &pid, &other);
            let calls = std::cell::Cell::new(0);
            let panic_on_fourth = || {
                calls.set(calls.get() + 1);
                assert_ne!(calls.get(), 4, "injected predicate unwind");
                true
            };
            let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if lane == "pid" {
                    drop(inbox.drain_where(|_| panic_on_fourth().into()));
                } else {
                    drop(inbox.drain_registered_where(|_| panic_on_fourth()));
                }
            }));
            assert!(failed.is_err());
            assert_eq!(ids(&inbox, lane), (0..8).collect::<Vec<_>>());
            // Subsequent drains recover the poisoned guard, preserve both FIFOs,
            // and retain the exact detached payloads and metadata.
            let taken: Vec<_> = if lane == "pid" {
                inbox
                    .drain_where(|to| (to == &pid).into())
                    .into_iter()
                    .map(|e| e.message)
                    .collect()
            } else {
                inbox
                    .drain_registered_where(|to| to.as_str() == "server")
                    .into_iter()
                    .map(|e| e.message)
                    .collect()
            };
            assert_eq!(taken.len(), selected);
            for (index, entry) in taken.iter().enumerate() {
                assert_eq!(entry.payload().as_portable_small(), Some(index as i64));
                assert!(matches!(entry.token(), StagedToken::Preserve));
                assert!(!entry.priority());
                assert!(
                    matches!(entry.from(), SelectedMessageFrom::Atom(atom) if atom.as_str() == "system")
                );
            }
            assert_eq!(ids(&inbox, lane), (selected as i64..8).collect::<Vec<_>>());
        }
    }
}

#[test]
#[ignore = "owning allocation identity and retained-capacity diagnostic"]
fn allocation_census() {
    let domain = VmIdentityDomain::new();
    let pid = domain.mint_pid(1, 0).unwrap();
    let other = domain.mint_pid(2, 0).unwrap();
    for lane in ["pid", "registered"] {
        for depth in [1_usize, 64, 4096] {
            for selected in [0, depth.div_ceil(2), depth] {
                let inbox = NativeMessageInbox::new();
                populate(&inbox, lane, depth, selected, &pid, &other);
                let storage = || {
                    if lane == "pid" {
                        let buf = inbox.buf.lock().unwrap();
                        (
                            buf.as_ptr() as usize,
                            buf.capacity(),
                            std::mem::size_of::<PidMessage>(),
                        )
                    } else {
                        let buf = inbox.registered.lock().unwrap();
                        (
                            buf.as_ptr() as usize,
                            buf.capacity(),
                            std::mem::size_of::<RegisteredMessage>(),
                        )
                    }
                };
                let (before, capacity, item_bytes) = storage();
                assert_eq!(scan(&inbox, lane, &pid, selected), selected);
                let (after, retained, _) = storage();
                println!(
                    "lane={lane} depth={depth} selected={selected} reused={} capacity_before={capacity} capacity_after={retained} item_bytes={item_bytes}",
                    before == after
                );
            }
        }
    }
}

#[test]
fn noncontiguous_selection_keeps_both_fifos() {
    let domain = VmIdentityDomain::new();
    let pid = domain.mint_pid(1, 0).unwrap();
    let other = domain.mint_pid(2, 0).unwrap();
    for lane in ["pid", "registered"] {
        let inbox = NativeMessageInbox::new();
        for index in 0..8 {
            if lane == "pid" {
                inbox.push(
                    if index % 2 == 0 {
                        pid.clone()
                    } else {
                        other.clone()
                    },
                    message(index),
                );
            } else {
                inbox.push_registered(
                    Atom::known(if index % 2 == 0 { "server" } else { "other" }),
                    message(index),
                );
            }
        }
        let taken: Vec<_> = if lane == "pid" {
            inbox
                .drain_where(|to| (to == &pid).into())
                .into_iter()
                .map(|entry| entry.message)
                .collect()
        } else {
            inbox
                .drain_registered_where(|to| to.as_str() == "server")
                .into_iter()
                .map(|entry| entry.message)
                .collect()
        };
        assert_eq!(
            taken
                .iter()
                .map(|entry| entry.payload().as_portable_small().unwrap())
                .collect::<Vec<_>>(),
            [0, 2, 4, 6]
        );
        assert_eq!(ids(&inbox, lane), [1, 3, 5, 7]);
        for entry in taken {
            assert!(matches!(entry.token(), StagedToken::Preserve));
            assert!(!entry.priority());
            assert!(
                matches!(entry.from(), SelectedMessageFrom::Atom(atom) if atom.as_str() == "system")
            );
        }
    }
}

#[test]
#[ignore = "burst-to-sparse retained backing diagnostic"]
fn sparse_capacity_census() {
    let domain = VmIdentityDomain::new();
    let pid = domain.mint_pid(1, 0).unwrap();
    let other = domain.mint_pid(2, 0).unwrap();
    for lane in ["pid", "registered"] {
        let inbox = NativeMessageInbox::new();
        populate(&inbox, lane, 4096, 4095, &pid, &other);
        let capacity = || {
            if lane == "pid" {
                inbox.buf.lock().unwrap().capacity()
            } else {
                inbox.registered.lock().unwrap().capacity()
            }
        };
        let burst = capacity();
        if lane == "pid" {
            drop(inbox.drain_where(|to| (to == &pid).into()));
        } else {
            drop(inbox.drain_registered_where(|to| to.as_str() == "server"));
        }
        assert_eq!(ids(&inbox, lane), [4095]);
        let sparse = capacity();
        if lane == "pid" {
            assert!(inbox.drain_where(|_| false.into()).is_empty());
        } else {
            assert!(inbox.drain_registered_where(|_| false).is_empty());
        }
        let rescanned = capacity();
        if lane == "pid" {
            drop(inbox.drain_where(|_| true.into()));
        } else {
            drop(inbox.drain_registered_where(|_| true));
        }
        assert!(ids(&inbox, lane).is_empty());
        println!(
            "lane={lane} burst_capacity={burst} sparse_capacity={sparse} rescanned_capacity={rescanned} empty_capacity={}",
            capacity()
        );
    }
}

#[test]
#[ignore = "returned sparse-buffer custody diagnostic"]
fn handoff_capacity_census() {
    let domain = VmIdentityDomain::new();
    let pid = domain.mint_pid(1, 0).unwrap();
    let other = domain.mint_pid(2, 0).unwrap();
    for lane in ["pid", "registered"] {
        let inbox = NativeMessageInbox::new();
        populate(&inbox, lane, 4096, 4095, &pid, &other);
        if lane == "pid" {
            drop(inbox.drain_where(|to| (to == &pid).into()));
            let taken = inbox.drain_where(|_| true.into());
            assert_eq!(taken.len(), 1);
            assert_eq!(taken[0].message.payload().as_portable_small(), Some(4095));
            println!(
                "lane={lane} returned_len={} returned_capacity={} returned_payload_bytes={} queue_capacity={}",
                taken.len(),
                taken.capacity(),
                taken.capacity() * std::mem::size_of::<PidMessage>(),
                inbox.buf.lock().unwrap().capacity()
            );
            drop(taken);
        } else {
            drop(inbox.drain_registered_where(|to| to.as_str() == "server"));
            let taken = inbox.drain_registered_where(|_| true);
            assert_eq!(taken.len(), 1);
            assert_eq!(taken[0].message.payload().as_portable_small(), Some(4095));
            println!(
                "lane={lane} returned_len={} returned_capacity={} returned_payload_bytes={} queue_capacity={}",
                taken.len(),
                taken.capacity(),
                taken.capacity() * std::mem::size_of::<RegisteredMessage>(),
                inbox.registered.lock().unwrap().capacity()
            );
            drop(taken);
        }
    }
}
