// Resource lifecycle and shared owner-registry measurements.
//
// Run: cargo bench -p dreamvm-resources --bench b6_resource_contention

#![allow(missing_docs)]

use std::hint::black_box;
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::thread;

use criterion::{Criterion, criterion_group, criterion_main};
use dreamvm_core_heap::cold_resources::ColdResourceTable;
use dreamvm_resources::{
    CorePid, NifResource, OnOwnerDown, Resource, ResourceOwner, ResourceOwnerRegistry,
};
use erly_symbols::Pid;

struct Bench;
impl NifResource for Bench {
    const RESOURCE_NAME: &'static str = "bench_resource";
    fn live_count() -> &'static AtomicUsize {
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        &COUNT
    }
}
impl OnOwnerDown for Bench {
    fn on_owner_down(&self, _owner: Pid) {
        black_box(());
    }
}

fn pid(n: u32) -> CorePid {
    CorePid::new(n, 0)
}

fn owner(registry: &Arc<ResourceOwnerRegistry>, pid: CorePid) -> ResourceOwner {
    registry.owner_for(pid)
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
    assert_eq!(
        res.with_value(|_| 1u64),
        Ok(1),
        "the timed callback must run against an open resource"
    );
    c.bench_function("with_value", |b| {
        b.iter(|| {
            let _ = res.with_value(|_| black_box(1u64));
        });
    });

    let mut table = ColdResourceTable::new();
    let id = res.alloc_in_cold_table(&mut table);
    assert!(
        Resource::<Bench>::from_cold_table(&table, id).is_ok(),
        "the timed lookup must resolve the planted table entry"
    );
    c.bench_function("downcast", |b| {
        b.iter(|| {
            let r = Resource::<Bench>::from_cold_table(&table, black_box(id));
            black_box(r.is_ok());
        });
    });

    let mut group = c.benchmark_group("owner_register");
    for threads in [1usize, 2, 4, 8] {
        group.bench_function(format!("{threads}t"), |b| {
            b.iter(|| {
                let reg = Arc::new(ResourceOwnerRegistry::new());
                thread::scope(|s| {
                    for t in 0..threads {
                        let reg = Arc::clone(&reg);
                        s.spawn(move || {
                            let owner = owner(&reg, pid(t as u32));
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

    c.bench_function("owner_fire", |b| {
        b.iter_batched(
            || {
                // Control: on an identical cohort the owner-down sweep
                // dispatches every tracked resource, so the measured body
                // times a complete sweep rather than a partial or empty one.
                let control_reg = Arc::new(ResourceOwnerRegistry::new());
                let control_owner = owner(&control_reg, pid(1));
                let control: Vec<_> = (0..256)
                    .map(|_| {
                        let r = Resource::new(Bench);
                        r.track_owner(&control_owner).unwrap();
                        r
                    })
                    .collect();
                assert_eq!(
                    control_reg.fire_owner_down(pid(1)),
                    control.len(),
                    "owner-down must dispatch every tracked resource"
                );
                drop(control);

                let reg = Arc::new(ResourceOwnerRegistry::new());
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
                let n = reg.fire_owner_down(pid(1));
                black_box((batch, reg, n))
            },
            criterion::BatchSize::SmallInput,
        );
    });
}

criterion_group!(benches, bench_resource);
criterion_main!(benches);
