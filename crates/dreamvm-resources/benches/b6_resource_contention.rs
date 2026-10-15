// Resource lifecycle and shared owner-registry measurements.
//
// create_drop/plain and create_drop/counted measure complete allocation and
// final release, with optional live counting. with_value measures synchronous
// access; downcast measures typed decoding from an existing resource reference.
//
// owner_register/1t..8t is an end-to-end threaded workload: thread creation and
// joining, resource creation, hook registration and final teardown all count.
// It does not isolate registration or mutex contention from those other costs.
// owner_fire prepares one owner and 256 resources outside timing, then measures
// canonical PID construction, registry drain and hook callbacks. Returning the
// resource batch and registry leaves final resource destruction to Criterion
// after timing.
//
// Run: cargo bench -p dreamvm-resources --bench b6_resource_contention
// Use current matched measurements before making a registry-sharding decision;
// historical end-to-end numbers do not establish isolated hook cost.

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
                // Criterion drops output after the measured interval. Keep
                // batch teardown before registry retirement, as before.
                black_box((batch, reg, n))
            },
            criterion::BatchSize::SmallInput,
        );
    });
}

criterion_group!(benches, bench_resource);
criterion_main!(benches);
