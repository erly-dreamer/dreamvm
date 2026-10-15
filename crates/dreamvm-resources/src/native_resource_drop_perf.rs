//! Typed native-resource create/final-release and populated monitor controls.
use super::*;
use crate::native_registration::{
    NativeResourceDomain, NativeResourceOpenMode, NativeResourceProcessLiveness,
    NativeResourceRegistration, NativeResourceSet, NativeResourceTransaction,
};
use dreamvm_bif_traits::LocalPidDomain;
use dreamvm_term::{Pid, VmIdentityDomain};
use std::hint::black_box;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Barrier, Mutex, Weak};

struct RustDrop(Arc<AtomicUsize>);
impl Drop for RustDrop {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}
struct Custom(Arc<AtomicUsize>);
fn destructor(
    value: Box<dyn Any + Send>,
    _: &mut dyn dreamvm_bif_traits::NifResourceCallbackEnv,
    _: NativeResourceTypeLease,
) {
    let value = value.downcast::<Custom>().unwrap();
    value.0.fetch_add(1, Ordering::Relaxed);
}
struct Monitored(u64);
static DOWN_CALLS: AtomicUsize = AtomicUsize::new(0);
fn down(
    value: &dyn Any,
    _: &mut dyn dreamvm_bif_traits::NifResourceCallbackEnv,
    _: NativeResourceTypeLease,
    _: Pid,
    _: LocalPidDomain,
    _: NativeResourceMonitor,
) {
    assert_eq!(value.downcast_ref::<Monitored>().unwrap().0, 17);
    DOWN_CALLS.fetch_add(1, Ordering::Relaxed);
}

// Unit-level liveness authority for one canonical PID. Exit removes that PID
// before invoking the same native-domain hook used by the process live set.
struct LivePid {
    pid: Pid,
    alive: AtomicBool,
    domain: Mutex<Option<Weak<NativeResourceDomain>>>,
}
impl NativeResourceProcessLiveness for LivePid {
    fn is_process_alive(&self, pid: &Pid) -> bool {
        pid == &self.pid && self.alive.load(Ordering::Acquire)
    }
    fn bind_native_resource_domain(&self, domain: Weak<NativeResourceDomain>) {
        let mut slot = self.domain.lock().unwrap();
        assert!(slot.is_none());
        *slot = Some(domain);
    }
}
impl LivePid {
    fn exit(&self) {
        assert!(self.alive.swap(false, Ordering::AcqRel));
        self.domain
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .upgrade()
            .unwrap()
            .process_exited(&self.pid);
    }
}

fn registration_set(domain: &Arc<NativeResourceDomain>) -> Arc<NativeResourceSet> {
    let mut transaction = NativeResourceTransaction::new("drop_perf", "resources");
    for registration in [
        NativeResourceRegistration::new::<u64>().with_name("plain"),
        NativeResourceRegistration::new::<RustDrop>().with_name("rust-drop"),
        NativeResourceRegistration::new::<Custom>()
            .with_name("custom")
            .with_destructor(Some(destructor)),
        NativeResourceRegistration::new::<Monitored>()
            .with_name("monitored")
            .with_down_callback(Some(down)),
    ] {
        transaction.register(registration).unwrap();
    }
    let set = Arc::new(
        transaction
            .finish()
            .bind_to_domain(Arc::clone(domain), "drop_perf"),
    );
    set.open_resource_types(NativeResourceOpenMode::Create)
        .unwrap();
    set
}

fn churn<T: Send + Sync + 'static, const MONITOR: bool>(
    make: impl Fn() -> T,
    set: &Arc<NativeResourceSet>,
    vm: &VmIdentityDomain,
    pid: &Pid,
    owner: u32,
    iterations: usize,
) {
    let lease = set.lease_for::<T>().unwrap();
    let mut env = super::tests::EmptyCallbackEnv::default();
    for index in 0..iterations {
        let reference = vm
            .mint_ref([owner, 0, u32::try_from(index).unwrap()])
            .unwrap();
        let resource = NativeResourceArc::new(make(), lease.clone(), reference).unwrap();
        if MONITOR {
            assert!(resource.monitor_process(pid).is_some());
        }
        drop(black_box(resource));
        if (index + 1).is_multiple_of(64) && lease.requires_finalization() {
            lease.domain().drain_finalizers(&mut env, 256);
        }
    }
}

fn pin(cpu: usize) {
    let mut set = rustix::thread::CpuSet::new();
    set.set(cpu);
    rustix::thread::sched_setaffinity(None, &set).unwrap();
    assert_eq!(rustix::thread::sched_getaffinity(None).unwrap(), set);
}

#[test]
#[ignore = "fixed-work native resource final-release qualification"]
fn fixed_work() {
    let case = std::env::var("DREAM_NATIVE_DROP_CASE").unwrap();
    let populated = std::env::var("DREAM_NATIVE_DROP_POPULATED").unwrap() == "1";
    let iterations: usize = std::env::var("DREAM_NATIVE_DROP_ITERS")
        .unwrap()
        .parse()
        .unwrap();
    let cpus: Vec<usize> = std::env::var("DREAM_NATIVE_DROP_CPUS")
        .unwrap()
        .split(',')
        .map(|s| s.parse().unwrap())
        .collect();
    assert!(iterations > 0 && !cpus.is_empty() && iterations.is_multiple_of(cpus.len()));
    let allowed = rustix::thread::sched_getaffinity(None).unwrap();
    for (i, &cpu) in cpus.iter().enumerate() {
        assert!(cpu < rustix::thread::CpuSet::MAX_CPU && allowed.is_set(cpu));
        assert!(!cpus[..i].contains(&cpu));
    }
    DOWN_CALLS.store(0, Ordering::Relaxed);
    let vm = VmIdentityDomain::new();
    let domain = Arc::new(NativeResourceDomain::new());
    domain.bind_identity_domain(&vm);
    let notifier = Arc::new(tokio::sync::Notify::new());
    let _scheduler = domain.attach_scheduler(true, Arc::clone(&notifier));
    let live = Arc::new(LivePid {
        pid: vm.mint_pid(17, 0).unwrap(),
        alive: AtomicBool::new(true),
        domain: Mutex::new(None),
    });
    domain.bind_process_liveness(
        LocalPidDomain::from_vm_domain(vm.clone()),
        Arc::clone(&live),
    );
    let set = registration_set(&domain);
    let mut retained = Vec::new();
    if populated {
        for i in 0..64 {
            let resource = NativeResourceArc::new(
                Monitored(17),
                set.lease_for::<Monitored>().unwrap(),
                vm.mint_ref([0, 0, i]).unwrap(),
            )
            .unwrap();
            assert!(resource.monitor_process(&live.pid).is_some());
            retained.push(resource);
        }
    }
    let barrier = Barrier::new(cpus.len());
    let work = iterations / cpus.len();
    let results = std::thread::scope(|scope| {
        let handles: Vec<_> = cpus
            .iter()
            .enumerate()
            .map(|(index, &cpu)| {
                let (case, set, vm, live, barrier) = (&case, &set, &vm, &live, &barrier);
                scope.spawn(move || {
                    pin(cpu);
                    let calls = Arc::new(AtomicUsize::new(0));
                    let owner = u32::try_from(index + 1).unwrap();
                    barrier.wait();
                    match case.as_str() {
                        "plain" => churn::<_, false>(|| 17u64, set, vm, &live.pid, owner, work),
                        "rust-drop" => churn::<_, false>(
                            || RustDrop(Arc::clone(&calls)),
                            set,
                            vm,
                            &live.pid,
                            owner,
                            work,
                        ),
                        "custom" => churn::<_, false>(
                            || Custom(Arc::clone(&calls)),
                            set,
                            vm,
                            &live.pid,
                            owner,
                            work,
                        ),
                        "down-empty" => {
                            churn::<_, false>(|| Monitored(17), set, vm, &live.pid, owner, work)
                        }
                        "down-live" => {
                            churn::<_, true>(|| Monitored(17), set, vm, &live.pid, owner, work)
                        }
                        _ => panic!("unknown drop case"),
                    }
                    (calls, work)
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().unwrap())
            .collect::<Vec<_>>()
    });
    let mut env = super::tests::EmptyCallbackEnv::default();
    while domain.drain_finalizers(&mut env, 256) > 0 {}
    for (calls, work) in results {
        assert_eq!(
            calls.load(Ordering::Relaxed),
            if matches!(case.as_str(), "rust-drop" | "custom") {
                work
            } else {
                0
            }
        );
        assert_eq!(Arc::strong_count(&calls), 1);
    }
    assert_eq!(DOWN_CALLS.load(Ordering::Relaxed), 0);
    // All churned allocations have retired. Only the 64 retained allocations
    // may now produce DOWN callbacks; stale cancelled monitors must not do so.
    live.exit();
    while domain.drain_finalizers(&mut env, 256) > 0 {}
    assert_eq!(DOWN_CALLS.load(Ordering::Relaxed), retained.len());
    drop(retained);
    assert!(!domain.has_pending_finalizers());
    assert_eq!(Arc::strong_count(&notifier), 1);
    println!(
        "work_digest={iterations}:{}",
        DOWN_CALLS.load(Ordering::Relaxed)
    );
}

#[test]
fn final_drop_removes_the_monitor_before_target_exit() {
    let vm = VmIdentityDomain::new();
    let domain = Arc::new(NativeResourceDomain::new());
    let notifier = Arc::new(tokio::sync::Notify::new());
    let _scheduler = domain.attach_scheduler(true, Arc::clone(&notifier));
    let live = Arc::new(LivePid {
        pid: vm.mint_pid(17, 0).unwrap(),
        alive: AtomicBool::new(true),
        domain: Mutex::new(None),
    });
    domain.bind_process_liveness(
        LocalPidDomain::from_vm_domain(vm.clone()),
        Arc::clone(&live),
    );
    let set = registration_set(&domain);
    let resource = NativeResourceArc::new(
        Monitored(17),
        set.lease_for::<Monitored>().unwrap(),
        vm.mint_ref([1, 0, 0]).unwrap(),
    )
    .unwrap();
    let key = NativeResourceAllocationKey::from_lease(&resource.allocation);
    let monitor = resource.monitor_process(&live.pid).unwrap();
    drop(resource);
    // A later exit silently discards dead Weak entries too. Check removal now,
    // while the target is still alive, rather than inferring it from callbacks.
    assert!(live.alive.load(Ordering::Acquire));
    assert!(!domain.demonitor_process(key, monitor, None));
}
