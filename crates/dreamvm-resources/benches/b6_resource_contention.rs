// B6 resource-contention rig (NIF-3). MEASUREMENT, not a pass/fail gate: it
// answers, with numbers, whether the NIF-3 additions carry a contention cost
// that would justify sharding the owner registry or changing the counting path.
//
// # What is measured and the guidance each case informs
//
//   create_drop/plain      -- `Resource::new` + drop: the pre-NIF-3 baseline
//                             (one Arc alloc, no counter, no registry).
//   create_drop/counted    -- `Resource::new` + drop: adds one relaxed
//                             atomic increment (construct) + decrement (drop).
//                             The gap vs `plain` is the resource_info counting
//                             overhead. Should be ~noise (a relaxed atomic).
//   with_value             -- one uncontended mutex lock/unlock (the access path).
//   downcast               -- `from_resource_ref`: Arc upcast + `Arc::downcast`
//                             (the typed-decode cost per BIF argument).
//   owner_register/1t..8t  -- N threads each registering owner-down hooks into
//                             ONE shared registry (the create-path lock). If this
//                             scales POORLY with thread count, the single
//                             `Mutex<HashMap>` is the contention point and a
//                             sharded / per-owner-striped registry is justified.
//                             If it scales fine, the single lock is adequate and
//                             sharding is premature (the guidance NIF-3 wants).
//   owner_fire             -- draining + firing one owner's hooks (the exit-sweep
//                             cost; runs once per process exit, not hot).
//
// Run: `cargo bench -p dreamvm-resources --bench b6_resource_contention`.
//
// # Guidance (measured on the dev box, OTP-free, quiet)
//
//   create_drop/plain     ~11.4 ns
//   create_drop/counted   ~19.4 ns   (+~8 ns: the resource_info atomic inc/dec)
//   with_value            ~9.2 ns    (one uncontended mutex)
//   downcast              ~8.9 ns    (Arc upcast + Arc::downcast per BIF arg)
//   owner_register 1t     ~57 µs / 256 regs  = ~223 ns/reg
//   owner_register 4t     ~320 µs / 1024 regs = ~313 ns/reg
//   owner_register 8t     ~832 µs / 2048 regs = ~406 ns/reg
//   owner_fire            ~9.7 µs / 256 hooks = ~38 ns/hook
//
// Verdict: the single `Mutex<HashMap>` owner registry is ADEQUATE. Registration
// is a create-path op (a resource is created far less often than it is used or
// dropped), and even at 8 contending threads it amortises to ~406 ns/reg -- the
// lock serialises but does not collapse. The counting overhead (+8 ns/create)
// and the typed downcast (~9 ns) are negligible next to the Arc allocation they
// ride on. Sharding the registry by owner-pid hash is the documented escape
// hatch IF a real workload shows a resource-creation STORM fanned across
// schedulers; NIF-3 does not pre-shard (no consumer exhibits it -- premature).

#![allow(missing_docs)]

use std::hint::black_box;
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::thread;

use criterion::{Criterion, criterion_group, criterion_main};

use dreamvm_resources::{
    NifResource, OnOwnerDown, Resource, ResourceOwner, ResourceOwnerRegistry, resource_registry,
};
use dreamvm_term::{Pid, VmIdentityDomain};

struct Bench;
impl NifResource for Bench {
    const RESOURCE_NAME: &'static str = "bench_resource";
    fn live_count() -> &'static AtomicUsize {
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        &COUNT
    }
}
impl OnOwnerDown for Bench {
    fn on_owner_down(&self, _owner: &Pid) {
        black_box(());
    }
}

fn pid(n: u32) -> Pid {
    test_domain().mint_pid(n, 0).expect("benchmark pid")
}

fn test_domain() -> &'static VmIdentityDomain {
    static DOMAIN: std::sync::OnceLock<VmIdentityDomain> = std::sync::OnceLock::new();
    DOMAIN.get_or_init(VmIdentityDomain::new)
}

fn owner(registry: &Arc<ResourceOwnerRegistry>, pid: Pid) -> ResourceOwner {
    resource_registry::set_current_registry(Arc::clone(registry));
    resource_registry::set_current_process(pid);
    let owner = ResourceOwner::current().expect("installed owner context");
    resource_registry::clear_current_registry();
    owner
}

fn bench_resource(c: &mut Criterion) {
    c.bench_function("create_drop/plain", |b| {
        b.iter(|| {
            let r = Resource::new_unregistered(black_box(0u64));
            black_box(&r);
        });
    });

    c.bench_function("create_drop/counted", |b| {
        b.iter(|| {
            let r = Resource::new(black_box(Bench));
            black_box(&r);
        });
    });

    let res = Resource::new(Bench);
    c.bench_function("with_value", |b| {
        b.iter(|| {
            let _ = res.with_value(|_| black_box(1u64));
        });
    });

    let rref = res.as_resource_ref();
    c.bench_function("downcast", |b| {
        b.iter(|| {
            let r = Resource::<Bench>::from_resource_ref(black_box(&rref));
            black_box(r.is_ok());
        });
    });

    // Owner-registry register under contention: N threads sharing one registry.
    let mut group = c.benchmark_group("owner_register");
    for threads in [1usize, 2, 4, 8] {
        group.bench_function(format!("{threads}t"), |b| {
            b.iter(|| {
                let reg = Arc::new(ResourceOwnerRegistry::new(test_domain().clone()));
                thread::scope(|s| {
                    for t in 0..threads {
                        let reg = Arc::clone(&reg);
                        s.spawn(move || {
                            let owner = owner(&reg, pid(t as u32));
                            // Each thread creates + registers a batch of resources.
                            let batch: Vec<_> = (0..256)
                                .map(|_| {
                                    let r = Resource::new(Bench);
                                    r.track_owner(&owner).unwrap();
                                    r
                                })
                                .collect();
                            black_box(&batch);
                        });
                    }
                });
            });
        });
    }
    group.finish();

    // Owner-fire (exit-sweep) cost for one owner holding a batch.
    c.bench_function("owner_fire", |b| {
        b.iter_batched(
            || {
                let reg = Arc::new(ResourceOwnerRegistry::new(test_domain().clone()));
                let owner = owner(&reg, pid(1));
                let batch: Vec<_> = (0..256)
                    .map(|_| {
                        let r = Resource::new(Bench);
                        r.track_owner(&owner).unwrap();
                        r
                    })
                    .collect();
                (reg, batch)
            },
            |(reg, batch)| {
                let n = reg.fire_owner_down(&pid(1));
                black_box((n, batch));
            },
            criterion::BatchSize::SmallInput,
        );
    });
}

criterion_group!(benches, bench_resource);
criterion_main!(benches);
