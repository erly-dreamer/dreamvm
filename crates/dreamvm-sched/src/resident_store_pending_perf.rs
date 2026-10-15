// Private fixed-work qualification of the actual pending index and Service consumer.
use super::*;
use crate::ProcessKernel;
use std::hint::black_box;
use std::sync::mpsc;
use std::time::Duration;

const DEADLINE: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug)]
enum Work {
    Deferred,
    Due,
    Rotate,
    Restore,
    Cancel,
    Custody,
    Pids,
}

impl Work {
    fn service(self) -> bool {
        matches!(self, Self::Deferred | Self::Due)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Phase {
    Ready,
    Done,
    Failed,
}

fn phase(events: &mpsc::Receiver<Phase>, expected: Phase, workers: usize) {
    for _ in 0..workers {
        assert_eq!(events.recv_timeout(DEADLINE).unwrap(), expected);
    }
}

fn command(commands: &mpsc::Receiver<()>) {
    commands.recv_timeout(DEADLINE).unwrap();
}

fn worker(
    work: Work,
    population: usize,
    rounds: usize,
    prefix: usize,
) -> (u64, usize, usize, usize) {
    let mut kernel = ProcessKernel::new();
    kernel.residents.claim_current_thread().unwrap();
    let pids: Vec<_> = (0..population)
        .map(|_| kernel.spawn_resident(SpawnOpts::default()))
        .collect();
    let addresses: Vec<_> = pids
        .iter()
        .map(|pid| kernel.residents.observe(pid).unwrap().unwrap())
        .collect();
    for pid in &pids {
        if work.service() {
            kernel
                .nominate_pending_resident_service(
                    pid,
                    1,
                    u64::from(matches!(work, Work::Deferred)),
                )
                .unwrap();
        } else {
            let prepared = kernel
                .residents
                .prepare_pending_pid(pid, PendingResidentKind::Action)
                .unwrap();
            kernel.residents.commit_prepared_pending(prepared);
        }
    }
    let kind = if work.service() {
        PendingResidentKind::Service
    } else {
        PendingResidentKind::Action
    };
    // Constructed index-eligibility fixture, not a physical migration replay.
    // Existing Store tests qualify actual migration withdrawal and restoration.
    for address in &addresses[..prefix] {
        kernel.residents.arena[address.slot.index()].migration_arrival_pending = true;
    }
    let capacity = kernel.residents.pending_index_mut(kind).order.capacity();
    let member_capacity = kernel.residents.pending_index_mut(kind).members.capacity();
    let mut digest = 0_u64;
    for _ in 0..rounds {
        let kernel = black_box(&mut kernel);
        match work {
            Work::Deferred => {
                assert!(black_box(kernel.pending_resident_service_due(0)).is_none());
                digest = digest.wrapping_add(population as u64);
            }
            Work::Due => {
                for pid in &pids {
                    let observed = kernel.pending_resident_service_due(0).unwrap();
                    assert_eq!(observed.pid(), pid);
                    assert!(
                        kernel
                            .residents
                            .complete_pending_service_front(&observed)
                            .unwrap()
                    );
                    digest = digest.wrapping_add(1);
                }
                assert!(kernel.pending_resident_service_due(0).is_none());
                for pid in &pids {
                    kernel.nominate_pending_resident_service(pid, 1, 0).unwrap();
                }
            }
            Work::Rotate => {
                for _ in 0..population.max(1) {
                    kernel.residents.rotate_local_pending(kind);
                    digest =
                        digest.wrapping_add(black_box(kernel.residents.pending_len(kind)) as u64);
                }
            }
            Work::Restore => {
                for _ in 0..population.max(1) {
                    let pending = kernel.residents.pending_index_mut(kind);
                    if let Some(address) = pending.order.iter().next().copied() {
                        pending.remove(address.slot);
                        pending.restore_prepared_front(address);
                        digest = digest.wrapping_add(black_box(address.slot.0) as u64 + 1);
                    }
                }
            }
            Work::Cancel => {
                // Reverse removal includes arbitrary positions, then reuses the
                // original capacity through the same prepare/commit operations.
                for address in addresses.iter().rev() {
                    let pending = kernel.residents.pending_index_mut(kind);
                    pending.remove(address.slot);
                    assert!(pending.prepare_insert(address.slot).unwrap());
                    pending.insert_prepared(*address);
                    digest = digest.wrapping_add(black_box(address.slot.0) as u64 + 1);
                }
            }
            Work::Custody => {
                // Index storage custody control, not a semantic drain: preserve
                // every original member, without conversion or contiguity work.
                let pending = kernel.residents.pending_index_mut(kind);
                let drained = pending.take();
                for address in &drained {
                    digest = digest.wrapping_add(black_box(address.slot.0) as u64 + 1);
                }
                pending.restore_drained_storage(drained);
            }
            Work::Pids => {
                let drained = kernel.residents.pending_pids(kind);
                assert_eq!(drained, pids);
                digest = digest.wrapping_add(black_box(drained.len()) as u64);
                for pid in &pids {
                    let prepared = kernel.residents.prepare_pending_pid(pid, kind).unwrap();
                    kernel.residents.commit_prepared_pending(prepared);
                }
            }
        }
    }
    let pending = kernel.residents.pending_index_mut(kind);
    let mut expected: Vec<_> = if matches!(work, Work::Cancel) && rounds > 0 {
        addresses.iter().rev().copied().collect()
    } else {
        addresses.clone()
    };
    if matches!(work, Work::Deferred | Work::Rotate) && population > prefix {
        let rotations = rounds.checked_mul(population.max(1)).unwrap();
        expected[prefix..].rotate_left(rotations % (population - prefix));
    }
    assert_eq!(pending.order.iter().copied().collect::<Vec<_>>(), expected);
    assert_eq!(pending.members.len(), population);
    assert!(
        expected
            .iter()
            .all(|address| pending.members.contains(&address.slot))
    );
    assert_eq!(pending.order.capacity(), capacity);
    assert_eq!(pending.members.capacity(), member_capacity);
    // These are requested backing extents, not allocator usable bytes or RSS.
    let order_bytes = capacity * std::mem::size_of::<ResidentAddress>();
    let header_bytes = std::mem::size_of::<PendingResidentIndex>();
    for address in &addresses[..prefix] {
        kernel.residents.arena[address.slot.index()].migration_arrival_pending = false;
    }
    (digest, order_bytes, header_bytes, member_capacity)
}

#[test]
fn fifo_contracts() {
    let mut kernel = ProcessKernel::new();
    kernel.residents.claim_current_thread().unwrap();
    let pids: Vec<_> = (0..3)
        .map(|_| kernel.spawn_resident(SpawnOpts::default()))
        .collect();
    let addresses: Vec<_> = pids
        .iter()
        .map(|pid| kernel.residents.observe(pid).unwrap().unwrap())
        .collect();
    for pid in &pids {
        let prepared = kernel
            .residents
            .prepare_pending_pid(pid, PendingResidentKind::Action)
            .unwrap();
        kernel.residents.commit_prepared_pending(prepared);
    }
    for step in 0..24 {
        kernel
            .residents
            .rotate_local_pending(PendingResidentKind::Action);
        assert_eq!(
            kernel.residents.pending_action.order.iter().next(),
            Some(&addresses[(step + 1) % 3])
        );
    }
    for (index, pid) in pids.iter().enumerate() {
        kernel
            .nominate_pending_resident_service(pid, 1, if index == 1 { 5 } else { 0 })
            .unwrap();
    }
    for index in [0, 2] {
        let observed = kernel.pending_resident_service_due(0).unwrap();
        assert_eq!(observed.pid(), &pids[index]);
        assert!(
            kernel
                .residents
                .complete_pending_service_front(&observed)
                .unwrap()
        );
    }
    assert!(kernel.pending_resident_service_due(0).is_none());
    let observed = kernel.pending_resident_service_due(5).unwrap();
    assert_eq!(observed.pid(), &pids[1]);
    assert!(
        kernel
            .residents
            .complete_pending_service_front(&observed)
            .unwrap()
    );
    assert!(kernel.pending_resident_service_due(5).is_none());
}

#[test]
#[ignore = "fixed-work pending FIFO ordinary-release qualification"]
fn fixed_work() {
    run_from_env();
}

pub(crate) fn run_from_env() {
    let work = match std::env::var("DREAM_PENDING_WORK").unwrap().as_str() {
        "deferred" => Work::Deferred,
        "due" => Work::Due,
        "rotate" => Work::Rotate,
        "restore" => Work::Restore,
        "cancel" => Work::Cancel,
        "custody" => Work::Custody,
        "pids" => Work::Pids,
        _ => panic!("unknown pending workload"),
    };
    let population: usize = std::env::var("DREAM_PENDING_POPULATION")
        .unwrap()
        .parse()
        .unwrap();
    let rounds: usize = std::env::var("DREAM_PENDING_ROUNDS")
        .unwrap()
        .parse()
        .unwrap();
    let prefix: usize = std::env::var("DREAM_PENDING_PREFIX")
        .unwrap_or_else(|_| "0".into())
        .parse()
        .unwrap();
    assert!(prefix <= population);
    assert!(prefix == 0 || matches!(work, Work::Deferred | Work::Rotate));
    let cpus: Vec<usize> = std::env::var("DREAM_PENDING_CPUS")
        .unwrap()
        .split(',')
        .map(|cpu| cpu.parse().unwrap())
        .collect();
    assert!(!cpus.is_empty() && rounds > 0);
    let available = rustix::thread::sched_getaffinity(None).unwrap();
    let mut distinct = HashSet::new();
    for &cpu in &cpus {
        assert!(cpu < rustix::thread::CpuSet::MAX_CPU);
        assert!(available.is_set(cpu) && distinct.insert(cpu));
    }
    let results = std::thread::scope(|scope| {
        let (report, events) = mpsc::channel();
        let mut controls = Vec::new();
        let mut handles = Vec::new();
        for &cpu in &cpus {
            let (send, commands) = mpsc::channel();
            controls.push(send);
            let report = report.clone();
            handles.push(scope.spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let mut affinity = rustix::thread::CpuSet::new();
                    affinity.set(cpu);
                    rustix::thread::sched_setaffinity(None, &affinity).unwrap();
                    assert_eq!(rustix::thread::sched_getaffinity(None).unwrap(), affinity);
                    report.send(Phase::Ready).unwrap();
                    command(&commands);
                    let result = worker(work, population, rounds, prefix);
                    report.send(Phase::Done).unwrap();
                    command(&commands);
                    result
                }));
                match result {
                    Ok(result) => result,
                    Err(incident) => {
                        let _ = report.send(Phase::Failed);
                        std::panic::resume_unwind(incident);
                    }
                }
            }));
        }
        drop(report);
        phase(&events, Phase::Ready, cpus.len());
        for control in &controls {
            control.send(()).unwrap();
        }
        phase(&events, Phase::Done, cpus.len());
        for control in &controls {
            control.send(()).unwrap();
        }
        handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert!(results.windows(2).all(|pair| pair[0] == pair[1]));
    let digest = results
        .iter()
        .fold(0_u64, |sum, row| sum.wrapping_add(row.0));
    println!(
        "PENDING_FIFO work={work:?} population_per_owner={population} prefix={prefix} rounds={rounds} owners={} work_digest={digest} results={results:?}",
        cpus.len()
    );
}
