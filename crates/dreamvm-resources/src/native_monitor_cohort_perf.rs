//! Actual monitor cohorts, opposite-index survivors and callback ordering.
use super::*;
use crate::native_resource::NativeResourceArc;
use dreamvm_term::{Pid, VmIdentityDomain};
use std::collections::HashSet;
use std::hint::black_box;
use std::sync::Barrier;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Event {
    monitor: NativeResourceMonitor,
    allocation: u32,
    target: Pid,
}
struct Value {
    allocation: u32,
    events: Arc<Mutex<Vec<Event>>>,
}
fn down(
    value: &dyn Any,
    _: &mut dyn dreamvm_bif_traits::NifResourceCallbackEnv,
    _: NativeResourceTypeLease,
    target: Pid,
    _: dreamvm_bif_traits::LocalPidDomain,
    monitor: NativeResourceMonitor,
) {
    let value = value.downcast_ref::<Value>().unwrap();
    value.events.lock().unwrap().push(Event {
        monitor,
        allocation: value.allocation,
        target,
    });
}

struct LiveSet {
    pid_domain: dreamvm_bif_traits::LocalPidDomain,
    alive: Mutex<HashSet<LocalNativeResourcePid>>,
    domain: Mutex<Option<Weak<NativeResourceDomain>>>,
}
impl NativeResourceProcessLiveness for LiveSet {
    fn is_process_alive(&self, pid: &Pid) -> bool {
        LocalNativeResourcePid::from_pid(pid, &self.pid_domain)
            .is_some_and(|key| self.alive.lock().unwrap().contains(&key))
    }
    fn bind_native_resource_domain(&self, domain: Weak<NativeResourceDomain>) {
        let mut slot = self.domain.lock().unwrap();
        assert!(slot.is_none());
        *slot = Some(domain);
    }
}
impl LiveSet {
    fn add(&self, pid: &Pid) {
        assert!(
            self.alive
                .lock()
                .unwrap()
                .insert(LocalNativeResourcePid::from_pid(pid, &self.pid_domain).unwrap())
        );
    }
    fn exit(&self, pid: &Pid) {
        self.forget(pid);
        let domain = self
            .domain
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .upgrade()
            .unwrap();
        domain.process_exited(pid);
    }
    fn forget(&self, pid: &Pid) {
        assert!(
            self.alive
                .lock()
                .unwrap()
                .remove(&LocalNativeResourcePid::from_pid(pid, &self.pid_domain).unwrap())
        );
    }
}

#[derive(Clone, Copy)]
enum Action {
    Exit,
    Drop,
    Demonitor,
}
#[derive(Clone, Copy)]
enum Shape {
    Dense,
    Mixed,
    Crossed,
    Fan,
}
struct Token {
    monitor: NativeResourceMonitor,
    allocation: usize,
    target: usize,
    background: bool,
    active: bool,
}

fn index_law(domain: &NativeResourceDomain, live_allocations: usize) {
    let state = domain.finalizers.lock().unwrap();
    assert_eq!(
        state.reservations,
        state.monitors.len() + state.queue.len() + live_allocations
    );
    for (monitor, entry) in &state.monitors {
        assert_eq!(
            state.by_target[&entry.target_key]
                .iter()
                .filter(|id| *id == monitor)
                .count(),
            1
        );
        assert_eq!(
            state.by_allocation[&entry.allocation_key]
                .iter()
                .filter(|id| *id == monitor)
                .count(),
            1
        );
    }
    for (target, bucket) in &state.by_target {
        assert!(!bucket.is_empty());
        assert!(bucket.windows(2).all(|ids| ids[0].serial < ids[1].serial));
        for id in bucket {
            assert_eq!(state.monitors[id].target_key, *target);
        }
    }
    for (allocation, bucket) in &state.by_allocation {
        assert!(!bucket.is_empty());
        assert!(bucket.windows(2).all(|ids| ids[0].serial < ids[1].serial));
        for id in bucket {
            assert_eq!(state.monitors[id].allocation_key, *allocation);
        }
    }
}

struct Owner<'a> {
    vm: &'a VmIdentityDomain,
    domain: &'a NativeResourceDomain,
    live: &'a LiveSet,
    lease: NativeResourceTypeLease,
    events: Arc<Mutex<Vec<Event>>>,
    expected: Vec<Event>,
    owner: u32,
    next_reference: u32,
    next_pid: u32,
}
impl Owner<'_> {
    fn pid(&mut self) -> Pid {
        self.next_pid = self.next_pid.checked_add(1).unwrap();
        self.vm.mint_pid(self.next_pid, self.owner).unwrap()
    }
    fn resource(&mut self) -> NativeResourceArc<Value> {
        self.next_reference = self.next_reference.checked_add(1).unwrap();
        NativeResourceArc::new(
            Value {
                allocation: self.next_reference,
                events: Arc::clone(&self.events),
            },
            self.lease.clone(),
            self.vm
                .mint_ref([self.owner, 0, self.next_reference])
                .unwrap(),
        )
        .unwrap()
    }
    fn batch<const CHECK: bool>(&mut self, action: Action, shape: Shape, count: usize) {
        let (allocations, targets) = match shape {
            Shape::Dense => (1, 1),
            Shape::Mixed if matches!(action, Action::Drop) => (2, 1),
            Shape::Mixed => (1, 2),
            Shape::Crossed => (4, 4),
            Shape::Fan if matches!(action, Action::Drop) => (1, count),
            Shape::Fan => (count, 1),
        };
        let mut resources: Vec<_> = (0..allocations).map(|_| Some(self.resource())).collect();
        let pids: Vec<_> = (0..targets).map(|_| self.pid()).collect();
        for pid in &pids {
            self.live.add(pid);
        }
        let dead = self.pid();
        let background = if matches!(shape, Shape::Mixed) { 64 } else { 0 };
        let mut tokens = Vec::with_capacity(count + background);
        for i in 0..count.max(background) {
            if i < count {
                let (allocation, target) = match shape {
                    Shape::Dense | Shape::Mixed => (0, 0),
                    Shape::Crossed => (i % 4, (i / 4) % 4),
                    Shape::Fan if matches!(action, Action::Drop) => (0, i),
                    Shape::Fan => (i, 0),
                };
                let resource = resources[allocation].as_ref().unwrap();
                let monitor = resource.monitor_process(&pids[target]).unwrap();
                let mut active = true;
                if CHECK && i % 7 == 3 {
                    assert!(resource.demonitor_process(monitor, None));
                    active = false;
                }
                tokens.push(Token {
                    monitor,
                    allocation,
                    target,
                    background: false,
                    active,
                });
                if CHECK && i % 17 == 0 {
                    // Dead-target rollback consumes a serial without retaining
                    // an entry, so sorted cohorts contain genuine gaps.
                    assert!(resource.monitor_process(&dead).is_none());
                }
            }
            if i < background {
                let (allocation, target) = if matches!(action, Action::Drop) {
                    (1, 0)
                } else {
                    (0, 1)
                };
                let monitor = resources[allocation]
                    .as_ref()
                    .unwrap()
                    .monitor_process(&pids[target])
                    .unwrap();
                tokens.push(Token {
                    monitor,
                    allocation,
                    target,
                    background: true,
                    active: true,
                });
            }
        }
        if CHECK {
            index_law(self.domain, resources.len());
            let previous = {
                let mut state = self.domain.finalizers.lock().unwrap();
                let previous = state.reservations;
                state.reservations = MAX_PENDING_NATIVE_RESOURCE_FINALIZERS;
                previous
            };
            assert!(
                resources[0]
                    .as_ref()
                    .unwrap()
                    .monitor_process(&pids[0])
                    .is_none()
            );
            self.domain.finalizers.lock().unwrap().reservations = previous;
            index_law(self.domain, resources.len());
        }
        let mut exited = vec![false; targets];
        match action {
            Action::Exit => {
                let served = if matches!(shape, Shape::Mixed) {
                    1
                } else {
                    targets
                };
                for target in 0..served {
                    for token in tokens
                        .iter()
                        .filter(|token| token.active && !token.background && token.target == target)
                    {
                        self.expected.push(Event {
                            monitor: token.monitor,
                            allocation: resources[token.allocation].as_ref().unwrap().allocation,
                            target: pids[target].clone(),
                        });
                    }
                    self.live.exit(&pids[target]);
                    exited[target] = true;
                }
            }
            Action::Drop => {
                let removed = if matches!(shape, Shape::Mixed) {
                    1
                } else {
                    allocations
                };
                for resource in resources.iter_mut().take(removed) {
                    drop(black_box(resource.take()));
                }
            }
            Action::Demonitor => {
                for token in tokens
                    .iter()
                    .filter(|token| token.active && !token.background)
                {
                    assert!(
                        resources[token.allocation]
                            .as_ref()
                            .unwrap()
                            .demonitor_process(token.monitor, None)
                    );
                }
            }
        }
        if CHECK {
            index_law(
                self.domain,
                resources.iter().filter(|r| r.is_some()).count(),
            );
        }
        for token in tokens
            .iter()
            .filter(|token| token.active && token.background)
        {
            assert!(
                resources[token.allocation]
                    .as_ref()
                    .unwrap()
                    .demonitor_process(token.monitor, None)
            );
        }
        if CHECK {
            index_law(
                self.domain,
                resources.iter().filter(|r| r.is_some()).count(),
            );
        }
        drop(resources);
        // These targets have no remaining fixture monitors. Discarding their
        // unit liveness records is not another measured process-exit request.
        for (pid, exited) in pids.iter().zip(exited) {
            if !exited {
                self.live.forget(pid);
            }
        }
    }
}

fn run<const CHECK: bool>(
    action: Action,
    shape: Shape,
    count: usize,
    total: usize,
    cpus: &[usize],
) -> u64 {
    assert!(count > 0 && total > 0 && !cpus.is_empty());
    assert!(total.is_multiple_of(count * cpus.len()));
    let vm = VmIdentityDomain::new();
    let domain = Arc::new(NativeResourceDomain::new());
    domain.bind_identity_domain(&vm);
    let notifier = Arc::new(tokio::sync::Notify::new());
    let _scheduler = domain.attach_scheduler(true, Arc::clone(&notifier));
    let live = Arc::new(LiveSet {
        pid_domain: dreamvm_bif_traits::LocalPidDomain::from_vm_domain(vm.clone()),
        alive: Mutex::new(HashSet::new()),
        domain: Mutex::new(None),
    });
    domain.bind_process_liveness(live.pid_domain.clone(), Arc::clone(&live));
    let mut transaction = NativeResourceTransaction::new("cohort_perf", "resources");
    transaction
        .register(NativeResourceRegistration::new::<Value>().with_down_callback(Some(down)))
        .unwrap();
    let set = Arc::new(
        transaction
            .finish()
            .bind_to_domain(Arc::clone(&domain), "cohort_perf"),
    );
    set.open_resource_types(NativeResourceOpenMode::Create)
        .unwrap();
    let barrier = Barrier::new(cpus.len());
    let results = std::thread::scope(|scope| {
        let handles: Vec<_> = cpus
            .iter()
            .enumerate()
            .map(|(index, &cpu)| {
                let (vm, domain, live, set, barrier) = (&vm, &domain, &live, &set, &barrier);
                scope.spawn(move || {
                    if !CHECK {
                        let mut affinity = rustix::thread::CpuSet::new();
                        affinity.set(cpu);
                        rustix::thread::sched_setaffinity(None, &affinity).unwrap();
                        assert_eq!(rustix::thread::sched_getaffinity(None).unwrap(), affinity);
                    }
                    let mut owner = Owner {
                        vm,
                        domain,
                        live,
                        lease: set.lease_for::<Value>().unwrap(),
                        events: Arc::new(Mutex::new(Vec::new())),
                        expected: Vec::new(),
                        owner: u32::try_from(index + 1).unwrap(),
                        next_reference: 0,
                        next_pid: 0,
                    };
                    let mut env = crate::native_resource::callback_env_for_tests();
                    barrier.wait();
                    for _ in 0..total / count / cpus.len() {
                        owner.batch::<CHECK>(action, shape, count);
                        while domain.drain_finalizers(&mut env, 4096) > 0 {}
                    }
                    owner
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().unwrap())
            .collect::<Vec<_>>()
    });
    let mut env = crate::native_resource::callback_env_for_tests();
    while domain.drain_finalizers(&mut env, 4096) > 0 {}
    index_law(&domain, 0);
    {
        let state = domain.finalizers.lock().unwrap();
        assert!(
            state.monitors.is_empty()
                && state.by_target.is_empty()
                && state.by_allocation.is_empty()
        );
        assert_eq!(state.reservations, 0);
    }
    assert!(live.alive.lock().unwrap().is_empty());
    let mut digest = 0u64;
    for mut owner in results {
        assert_eq!(Arc::strong_count(&owner.events), 1);
        let mut events = owner.events.lock().unwrap();
        if cpus.len() == 1 {
            assert_eq!(*events, owner.expected);
        }
        // Concurrent drainers may finish callbacks out of enqueue order. Check
        // exact membership there; the single-owner row verifies token FIFO.
        events.sort_unstable_by_key(|event| event.monitor.serial);
        owner
            .expected
            .sort_unstable_by_key(|event| event.monitor.serial);
        assert_eq!(*events, owner.expected);
        let hash = events.iter().fold(0xcbf29ce484222325u64, |hash, event| {
            (hash ^ u64::from(event.allocation) ^ (u64::from(event.target.id()) << 32))
                .wrapping_mul(0x100000001b3)
        });
        digest = digest.wrapping_add(hash);
    }
    assert_eq!(Arc::strong_count(&notifier), 1);
    digest
}

#[test]
fn actual_cohorts_preserve_indexes_order_and_reservations() {
    for action in [Action::Exit, Action::Drop, Action::Demonitor] {
        for shape in [Shape::Dense, Shape::Mixed, Shape::Crossed, Shape::Fan] {
            for count in [1, 16, 17, 256] {
                run::<true>(action, shape, count, count * 2, &[0]);
            }
        }
    }
}

#[test]
fn cohort_exit_racing_final_release_retires_every_reservation() {
    for round in 0..64 {
        let vm = VmIdentityDomain::new();
        let domain = Arc::new(NativeResourceDomain::new());
        domain.bind_identity_domain(&vm);
        let notify = Arc::new(tokio::sync::Notify::new());
        let _scheduler = domain.attach_scheduler(true, Arc::clone(&notify));
        let live = Arc::new(LiveSet {
            pid_domain: dreamvm_bif_traits::LocalPidDomain::from_vm_domain(vm.clone()),
            alive: Mutex::new(HashSet::new()),
            domain: Mutex::new(None),
        });
        domain.bind_process_liveness(live.pid_domain.clone(), Arc::clone(&live));
        let mut transaction = NativeResourceTransaction::new("cohort_race", "resources");
        transaction
            .register(NativeResourceRegistration::new::<Value>().with_down_callback(Some(down)))
            .unwrap();
        let set = Arc::new(
            transaction
                .finish()
                .bind_to_domain(Arc::clone(&domain), "cohort_race"),
        );
        set.open_resource_types(NativeResourceOpenMode::Create)
            .unwrap();
        let events = Arc::new(Mutex::new(Vec::new()));
        let resource = NativeResourceArc::new(
            Value {
                allocation: round,
                events: Arc::clone(&events),
            },
            set.lease_for::<Value>().unwrap(),
            vm.mint_ref([0, 0, round + 1]).unwrap(),
        )
        .unwrap();
        let pid = vm.mint_pid(round + 1, 1).unwrap();
        live.add(&pid);
        let monitors: Vec<_> = (0..256)
            .map(|_| resource.monitor_process(&pid).unwrap())
            .collect();
        let barrier = Barrier::new(2);
        std::thread::scope(|scope| {
            let gate = &barrier;
            scope.spawn(move || {
                gate.wait();
                drop(resource);
            });
            barrier.wait();
            live.exit(&pid);
        });
        let mut env = crate::native_resource::callback_env_for_tests();
        while domain.drain_finalizers(&mut env, 4096) > 0 {}
        index_law(&domain, 0);
        let state = domain.finalizers.lock().unwrap();
        assert!(
            state.monitors.is_empty()
                && state.by_target.is_empty()
                && state.by_allocation.is_empty()
        );
        assert_eq!(state.reservations, 0);
        drop(state);
        assert_eq!(Arc::strong_count(&events), 1);
        let events = events.lock().unwrap();
        // No drainer runs during the race. The first successful upgrade pins
        // the allocation for all remaining jobs; otherwise all upgrades fail.
        assert!(events.is_empty() || events.len() == monitors.len());
        for (event, monitor) in events.iter().zip(&monitors) {
            assert_eq!(event.monitor, *monitor);
            assert_eq!(event.allocation, round);
            assert_eq!(event.target, pid);
        }
        assert_eq!(Arc::strong_count(&notify), 1);
    }
}

#[test]
#[ignore = "fixed-work monitor cohort release qualification"]
fn fixed_work() {
    let action = match std::env::var("DREAM_COHORT_ACTION").unwrap().as_str() {
        "exit" => Action::Exit,
        "drop" => Action::Drop,
        "demonitor" => Action::Demonitor,
        _ => panic!("unknown action"),
    };
    let shape = match std::env::var("DREAM_COHORT_SHAPE").unwrap().as_str() {
        "dense" => Shape::Dense,
        "mixed" => Shape::Mixed,
        "crossed" => Shape::Crossed,
        "fan" => Shape::Fan,
        _ => panic!("unknown shape"),
    };
    let count: usize = std::env::var("DREAM_COHORT_N").unwrap().parse().unwrap();
    let total: usize = std::env::var("DREAM_COHORT_TOTAL")
        .unwrap()
        .parse()
        .unwrap();
    let cpus: Vec<usize> = std::env::var("DREAM_COHORT_CPUS")
        .unwrap()
        .split(',')
        .map(|s| s.parse().unwrap())
        .collect();
    let allowed = rustix::thread::sched_getaffinity(None).unwrap();
    for (i, &cpu) in cpus.iter().enumerate() {
        assert!(cpu < rustix::thread::CpuSet::MAX_CPU && allowed.is_set(cpu));
        assert!(!cpus[..i].contains(&cpu));
    }
    let digest = run::<false>(action, shape, count, total, &cpus);
    println!("work_digest={total}:{digest}");
    println!(
        "monitor_entry_bytes={}",
        std::mem::size_of::<NativeResourceMonitorEntry>()
    );
}
