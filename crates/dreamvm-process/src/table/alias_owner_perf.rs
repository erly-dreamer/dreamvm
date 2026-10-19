//! Fixed whole-command standalone halt and shared alias-component work.
//!
//! See `benches/alias_owner.md` and its fixed input JSON for the contract.
use std::hint::black_box;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use crate::alias_registry::{
    CompletionSender, SharedAliasRegistry, reserve_selected_process_alias_options,
};
use crate::{ProcessState, ProcessTable, SpawnOpts};
use dreamvm_atom_table::AtomTable;
use dreamvm_term::{OwnedTerm, Pid, Ref, SchedulerTermLease, VmIdentityDomain};

const PHASE: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Work {
    Halt,
    Reply,
}

struct Input {
    work: Work,
    retained: usize,
    prefill: usize,
    retained_owners: usize,
    target_aliases: usize,
    total: usize,
    cpus: Vec<usize>,
}

fn number(name: &str, default: usize) -> usize {
    std::env::var(name).map_or(default, |value| value.parse().expect("unsigned input"))
}

fn input() -> Input {
    let work = match std::env::var("DREAM_ALIAS_OWNER_WORK")
        .as_deref()
        .unwrap_or("halt")
    {
        "halt" => Work::Halt,
        "reply" => Work::Reply,
        _ => panic!("work must be halt or reply"),
    };
    let cpus: Vec<usize> = std::env::var("DREAM_ALIAS_OWNER_CPUS")
        .expect("explicit pinned CPU list")
        .split(',')
        .map(|value| value.parse().expect("CPU number"))
        .collect();
    let allowed = core_affinity::get_core_ids().expect("affinity is available");
    assert!(matches!(cpus.len(), 1 | 4));
    for (index, cpu) in cpus.iter().enumerate() {
        assert!(!cpus[..index].contains(cpu), "distinct CPUs");
        assert!(
            allowed.iter().any(|core| core.id == *cpu),
            "CPU must be allowed"
        );
    }
    let retained = number("DREAM_ALIAS_OWNER_RETAINED", 0);
    let prefill = number("DREAM_ALIAS_OWNER_PREFILL", retained);
    let retained_owners = number("DREAM_ALIAS_OWNER_RETAINED_OWNERS", 1);
    let target_aliases = number("DREAM_ALIAS_OWNER_TARGET_ALIASES", 0);
    let total = number("DREAM_ALIAS_OWNER_TOTAL", 8192);
    assert!(retained <= prefill && prefill <= 65536);
    assert!(matches!(retained_owners, 1 | 64));
    assert!(matches!(target_aliases, 0 | 1 | 64));
    assert!((1..=65536).contains(&total) && total.is_multiple_of(cpus.len()));
    assert!(work != Work::Reply || target_aliases == 1);
    Input {
        work,
        retained,
        prefill,
        retained_owners,
        target_aliases,
        total,
        cpus,
    }
}

fn alias(domain: &VmIdentityDomain, worker: usize, sequence: usize) -> Ref {
    // Word two stays zero: ordinary references reserve marker bits there.
    domain
        .mint_ref([
            u32::try_from(worker).unwrap(),
            0,
            u32::try_from(sequence).unwrap(),
        ])
        .expect("bounded ordinary reference")
}

fn publish(table: &mut ProcessTable) -> Pid {
    let pid = table
        .reserve_direct_process(SpawnOpts::default())
        .expect("one bare standalone process admits")
        .publish(table);
    assert!(table.contains(&pid));
    assert!(table.live_set_handle().contains(&pid));
    pid
}

fn close(table: &mut ProcessTable, pid: &Pid) {
    assert!(table.contains(pid));
    assert!(table.live_set_handle().contains(pid));
    table.remove_process_halted(pid);
    assert!(!table.contains(pid));
    assert!(!table.live_set_handle().contains(pid));
}

fn sibling_table(
    directory: Arc<crate::PidDirectory>,
    atoms: Arc<AtomTable>,
    domain: VmIdentityDomain,
    lease: SchedulerTermLease,
) -> ProcessTable {
    // Benchmark-only composition of the original canonical owner. The anchor
    // alone retains runtime/term ownership; this state borrows its exact lease.
    let state = ProcessState::with_pid_directory_and_defaults_in_domain(
        directory,
        atoms,
        Arc::new(crate::SpawnDefaultsStore::new()),
        Arc::new(crate::PendingWorkDefaultsStore::new()),
        domain,
        lease,
    );
    ProcessTable {
        processes: super::LocalPidMap::new(),
        pending_work_limited_processes: std::collections::HashSet::new(),
        table_seat_authority: Arc::new(super::ProcessTableSeatAuthority),
        pending_fiber_apply_cancels: super::OwnedBatchQueue::new(),
        pending_work: super::PendingWorkIndex::default(),
        pending_self_gc: false,
        pending_self_system_task: false,
        pending_self_signal_drain: false,
        state,
    }
}

fn target_aliases(
    registry: &SharedAliasRegistry,
    domain: &VmIdentityDomain,
    pid: &Pid,
    worker: usize,
    start: usize,
    count: usize,
) {
    for offset in 0..count {
        let reference = alias(domain, worker, start + offset);
        assert!(
            reserve_selected_process_alias_options(
                registry,
                reference,
                pid.clone(),
                offset.is_multiple_of(2),
                true,
            )
            .expect("fresh target alias reserves")
            .commit()
        );
    }
}

#[derive(Debug)]
enum Phase {
    Ready(usize),
    Done(usize, usize, u64),
    Failed(usize),
}

pub(crate) fn run() {
    let input = input();
    println!(
        "alias_owner work={:?} owners={} retained={} prefill={} retained_owners={} target_aliases={} total={} candidate={} topology=one-vm-shared-directory-and-alias-registry library_profiles=verify-from-cargo-artifacts",
        input.work,
        input.cpus.len(),
        input.retained,
        input.prefill,
        input.retained_owners,
        input.target_aliases,
        input.total,
        cfg!(feature = "process-owner-alias-index")
    );
    let atoms = Arc::new(AtomTable::default());
    let mut anchor = ProcessTable::new(atoms.clone());
    let domain = anchor.identity_domain().clone();
    let directory = anchor.pid_directory_handle();
    let leases = (0..input.cpus.len())
        .map(|_| {
            anchor
                ._standalone_term_domain_owner
                .as_ref()
                .expect("benchmark anchor retains the term-domain owner")
                .acquire_scheduler_lease()
                .expect("same-VM sibling scheduler lease admits")
        })
        .collect::<Vec<_>>();
    let registry = anchor.alias_registry_handle();
    let background: Vec<_> = (0..input.retained_owners)
        .map(|_| publish(&mut anchor))
        .collect();
    let mut retained = Vec::with_capacity(input.prefill);
    {
        let mut aliases = registry.write().unwrap();
        for sequence in 0..input.prefill {
            let reference = alias(&domain, 0, sequence);
            let owner = &background[sequence % background.len()];
            aliases.insert(reference.clone(), owner.clone());
            retained.push((reference, owner.clone()));
        }
        for (reference, owner) in retained.drain(input.retained..) {
            assert_eq!(aliases.remove(&reference), Some(owner));
        }
    }
    let channels = [
        alias(&domain, 0, input.prefill),
        alias(&domain, 0, input.prefill + 1),
    ];
    let completions = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    {
        let mut aliases = registry.write().unwrap();
        let completed = completions.clone();
        aliases.insert_channel(
            channels[0].clone(),
            CompletionSender::new_owned(move |_| {
                completed.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }),
        );
        let completed = completions.clone();
        aliases.insert_monitored_channel(
            channels[1].clone(),
            background[0].clone(),
            CompletionSender::new_owned(move |_| {
                completed.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }),
        );
    }
    let (phase_send, phases) = mpsc::channel();
    let mut receipts = vec![None; input.cpus.len()];
    std::thread::scope(|scope| {
        let mut commands = Vec::new();
        for (index, (cpu, lease)) in input.cpus.iter().copied().zip(leases).enumerate() {
            let (send, receive) = mpsc::channel::<Instant>();
            commands.push(send);
            let phase_send = phase_send.clone();
            let atoms = atoms.clone();
            let domain = domain.clone();
            let directory = directory.clone();
            let registry = registry.clone();
            let input = &input;
            std::thread::Builder::new()
                .name(format!("alias-owner-{index}"))
                .stack_size(16 * 1024 * 1024)
                .spawn_scoped(scope, move || {
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        assert!(core_affinity::set_for_current(core_affinity::CoreId {
                            id: cpu
                        }));
                        let actual =
                            core_affinity::get_core_ids().expect("pinned affinity readback");
                        assert_eq!(actual.len(), 1);
                        assert_eq!(actual[0].id, cpu);
                        let mut table =
                            sibling_table(directory.clone(), atoms, domain.clone(), lease);
                        table.set_alias_registry(registry.clone());
                        assert!(table.identity_domain().same_vm(&domain));
                        assert!(table.term_domain_lease().belongs_to_vm(&domain));
                        assert!(Arc::ptr_eq(&table.pid_directory_handle(), &directory));
                        assert!(Arc::ptr_eq(&table.alias_registry_handle(), &registry));
                        let persistent = (input.work == Work::Reply).then(|| publish(&mut table));
                        phase_send.send(Phase::Ready(index)).unwrap();
                        let deadline = receive.recv_timeout(PHASE).expect("bounded parent Go");
                        let count = input.total / input.cpus.len();
                        let mut digest = 0u64;
                        for operation in 0..count {
                            assert!(Instant::now() < deadline, "bounded actual work");
                            let start = operation * input.target_aliases.max(1);
                            if let Some(owner) = &persistent {
                                let reference = alias(&domain, index + 1, start);
                                assert!(
                                    reserve_selected_process_alias_options(
                                        &registry,
                                        reference.clone(),
                                        owner.clone(),
                                        true,
                                        true,
                                    )
                                    .expect("reply alias reserves")
                                    .commit()
                                );
                                assert_eq!(
                                    registry.read().unwrap().get(&reference),
                                    Some(owner.clone())
                                );
                                registry.write().unwrap().consume_reply(&reference, owner);
                                assert_eq!(registry.read().unwrap().get(&reference), None);
                            } else {
                                let owner = publish(&mut table);
                                target_aliases(
                                    &registry,
                                    &domain,
                                    &owner,
                                    index + 1,
                                    start,
                                    input.target_aliases,
                                );
                                close(&mut table, &owner);
                                let aliases = registry.read().unwrap();
                                for offset in 0..input.target_aliases {
                                    let reference = alias(&domain, index + 1, start + offset);
                                    assert_eq!(aliases.get(&reference), None);
                                    assert!(!aliases.is_priority(&reference));
                                }
                            }
                            digest = digest.wrapping_add((operation + 1) as u64);
                            black_box(&mut table);
                        }
                        if let Some(owner) = persistent {
                            close(&mut table, &owner);
                        }
                        assert_eq!(table.len(), 0);
                        drop(table);
                        phase_send.send(Phase::Done(index, count, digest)).unwrap();
                    }));
                    if result.is_err() {
                        let _ = phase_send.send(Phase::Failed(index));
                    }
                })
                .expect("worker starts");
        }
        drop(phase_send);
        let ready_deadline = Instant::now() + PHASE;
        let mut ready = vec![false; input.cpus.len()];
        for _ in &input.cpus {
            match phases.recv_timeout(ready_deadline.saturating_duration_since(Instant::now())) {
                Ok(Phase::Ready(index)) if !ready[index] => ready[index] = true,
                other => panic!("worker readiness failed: {other:?}"),
            }
        }
        let deadline = Instant::now() + PHASE;
        for command in &commands {
            command.send(deadline).unwrap();
        }
        for _ in &input.cpus {
            match phases.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(Phase::Done(index, count, digest)) if receipts[index].is_none() => {
                    receipts[index] = Some((count, digest));
                }
                Ok(Phase::Failed(index)) => panic!("worker {index} failed"),
                other => panic!("worker completion failed: {other:?}"),
            }
        }
    });
    let count = input.total / input.cpus.len();
    let expected = (count as u64) * ((count + 1) as u64) / 2;
    assert!(
        receipts
            .iter()
            .all(|receipt| *receipt == Some((count, expected)))
    );
    let senders = {
        let mut aliases = registry.write().unwrap();
        assert_eq!(aliases.len(), input.retained + channels.len());
        for (reference, owner) in &retained {
            assert_eq!(aliases.get(reference), Some(owner.clone()));
        }
        channels
            .iter()
            .map(|reference| {
                aliases
                    .take_channel(reference)
                    .expect("target halt preserves channels")
            })
            .collect::<Vec<_>>()
    };
    for sender in senders {
        sender.send_owned(OwnedTerm::portable_atom(erly_symbols::Atom::known("ok")));
    }
    assert_eq!(completions.load(std::sync::atomic::Ordering::Relaxed), 2);
    assert!(
        registry
            .write()
            .unwrap()
            .take_channel_monitors(&background[0])
            .is_empty()
    );
    for owner in background {
        close(&mut anchor, &owner);
    }
    assert!(registry.read().unwrap().is_empty());
    println!(
        "work_digest={}:{}:{} retained_verified={} channels_completed=2 original_retired=true",
        input.total,
        input.cpus.len(),
        expected,
        input.retained
    );
}
