//! Atomic process-owned cohort detachment coverage.

use core::{any::Any, convert::Infallible, num::NonZeroUsize};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use dreamvm_gc::{
    ProcessHeap, ProcessOwnedTermCohortDetachCancellation, ProcessOwnedTermCohortDetachFailure,
    ProcessOwnedTermFanoutDetachFailure, ProcessTermScope,
    ReplacementOwnerExitFanoutRejection, Rootset, fanout_replacement_owner_exit_reason,
};
use dreamvm_term::{
    AtomIndex, ErasedResource, ExecutionWord, PreparedTermBuildPlan, ResourceRef,
    SchedulerTermLease, TermBuildRootMap, VmIdentityDomain, VmIdentityRuntimeOwner, atom_registry,
};

fn with_detach_scope<R>(
    heap: &mut ProcessHeap,
    run: impl for<'scope> FnOnce(
        ProcessTermScope<'scope>,
        &mut Option<ProcessOwnedTermCohortDetachCancellation>,
    ) -> R,
) -> R {
    let mut cancellation = None;
    let result = heap.with_term_scope(|scope| run(scope, &mut cancellation));
    if let Some(cancellation) = cancellation {
        assert!(cancellation.retire().is_ok());
    }
    result
}

fn install_compound(
    heap: &mut ProcessHeap,
    lease: &dreamvm_term::SchedulerTermLease,
) -> dreamvm_term::ExecutionWord {
    let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let value = builder.small(73)?;
        let tuple = builder.tuple(&[value])?;
        builder.select_result(tuple)
    })
    .unwrap();
    let commit = heap
        .with_term_scope(|mut scope| {
            scope
                .prepare_term_build(
                    lease,
                    plan,
                    TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                    |_| -> Result<AtomIndex, Infallible> { unreachable!() },
                    |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                )
                .unwrap()
                .build()
        })
        .unwrap();
    let mut output = heap.with_term_scope(|scope| scope.nil());
    commit.into_parts().0.publish_into(&mut output);
    output
}

fn install_aliased_compound(heap: &mut ProcessHeap, lease: &SchedulerTermLease) -> ExecutionWord {
    let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let value = builder.small(73)?;
        let shared = builder.tuple(&[value])?;
        let aliases = builder.tuple(&[shared, shared])?;
        builder.select_result(aliases)
    })
    .unwrap();
    let commit = heap
        .with_term_scope(|mut scope| {
            scope
                .prepare_term_build(
                    lease,
                    plan,
                    TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                    |_| -> Result<AtomIndex, Infallible> { unreachable!() },
                    |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                )
                .unwrap()
                .build()
        })
        .unwrap();
    let mut output = heap.with_term_scope(|scope| scope.nil());
    commit.into_parts().0.publish_into(&mut output);
    output
}

fn assert_aliased_compound(heap: &mut ProcessHeap, word: ExecutionWord) {
    heap.with_term_scope(|mut scope| {
        scope
            .with_term_ref(word, |tuple| {
                assert_eq!(tuple.tuple_arity().unwrap(), Some(2));
                assert!(
                    tuple
                        .with_tuple_element(0, |left| {
                            tuple
                                .with_tuple_element(1, |right| left.exact_equal(&right).unwrap())
                                .unwrap()
                                .unwrap()
                        })
                        .unwrap()
                        .unwrap()
                );
            })
            .unwrap();
    });
}

struct CountedResource(Arc<AtomicUsize>);

impl ErasedResource for CountedResource {
    fn is_closed(&self) -> bool {
        false
    }

    fn force_close(&self) {}

    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl Drop for CountedResource {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

fn install_resource(
    heap: &mut ProcessHeap,
    lease: &SchedulerTermLease,
    resource: ResourceRef,
) -> ExecutionWord {
    let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let resource = builder.resource(resource)?;
        builder.select_result(resource)
    })
    .unwrap();
    let commit = heap
        .with_term_scope(|mut scope| {
            scope
                .prepare_term_build(
                    lease,
                    plan,
                    TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                    |_| -> Result<AtomIndex, Infallible> { unreachable!() },
                    |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                )
                .unwrap()
                .build()
        })
        .unwrap();
    let mut output = heap.with_term_scope(|scope| scope.nil());
    commit.into_parts().0.publish_into(&mut output);
    output
}

#[test]
fn mixed_detach_preserves_portable_roles_and_compound_aliases() {
    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut source = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let compound = install_compound(&mut source, &lease);
    let kill = source.with_term_scope(|scope| {
        scope
            .atom(&atom_registry::intern("kill"))
            .expect("the canonical atom fits an execution word")
    });
    let small = source.with_term_scope(|scope| {
        scope
            .small(19)
            .expect("the test value fits the small domain")
    });
    let roots = [kill, compound, compound, small];

    let cohort = with_detach_scope(&mut source, |mut scope, retirement| {
        scope.detach_owned_term_cohort(&lease, &roots, retirement)
    })
        .result
        .unwrap();
    assert_eq!(cohort.len(), roots.len());
    source.with_term_scope(|mut scope| {
        scope
            .with_term_ref(compound, |term| {
                assert_eq!(term.tuple_arity().unwrap(), Some(1));
            })
            .unwrap();
    });

    let mut destination = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let mut outputs = destination.with_term_scope(|scope| [scope.nil(); 4]);
    destination
        .with_term_scope(|mut scope| {
            scope
                .prepare_same_vm_owned_term_cohort_install(
                    &lease,
                    cohort,
                    |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
                    &mut outputs,
                    |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                )
                .unwrap()
                .install()
        })
        .unwrap();

    assert_eq!(outputs[1], outputs[2], "one source locus remains one alias");
    destination.with_term_scope(|mut scope| {
        scope
            .with_term_ref(outputs[0], |term| {
                assert!(
                    term.as_atom()
                        .unwrap()
                        .is_some_and(|atom| atom.as_str() == "kill")
                );
            })
            .unwrap();
        scope
            .with_term_ref(outputs[1], |term| {
                assert_eq!(term.tuple_arity().unwrap(), Some(1));
            })
            .unwrap();
        scope
            .with_term_ref(outputs[3], |term| assert_eq!(term.as_small(), Some(19)))
            .unwrap();
    });
}

#[test]
fn empty_detach_rejects_without_touching_the_heap() {
    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let before = heap.observation();
    let rejection = with_detach_scope(&mut heap, |mut scope, retirement| {
        scope.detach_owned_term_cohort(&lease, &[], retirement)
    })
        .result
        .unwrap_err();
    assert!(matches!(
        rejection,
        ProcessOwnedTermCohortDetachFailure::Empty
    ));
    assert_eq!(heap.observation(), before);
}

#[test]
fn fanout_detaches_once_into_exact_destination_prefixes() {
    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut source = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let compound = install_compound(&mut source, &lease);
    let trace = source.with_term_scope(|scope| {
        scope
            .atom(&atom_registry::intern("trace_label"))
            .expect("the canonical atom fits an execution word")
    });
    let roots = [compound, trace];
    let arities = [
        NonZeroUsize::new(1).unwrap(),
        NonZeroUsize::new(2).unwrap(),
        NonZeroUsize::new(1).unwrap(),
    ];

    let fanout = with_detach_scope(&mut source, |mut scope, retirement| {
        scope.detach_owned_term_fanout(&lease, &roots, &arities, retirement)
    })
        .unwrap();
    source.with_term_scope(|mut scope| {
        scope
            .with_term_ref(compound, |term| {
                assert_eq!(term.tuple_arity().unwrap(), Some(1));
            })
            .unwrap();
    });

    let mut cohorts = fanout.into_cohorts();
    assert_eq!(cohorts.len(), arities.len());
    assert_eq!(cohorts.next().unwrap().len(), 1);
    let traced = cohorts.next().unwrap();
    assert_eq!(traced.len(), 2);
    let mut roles = traced.into_terms();
    assert!(roles.next().unwrap().as_portable_atom().is_none());
    assert_eq!(
        roles
            .next()
            .unwrap()
            .as_portable_atom()
            .map(|atom| atom.as_str()),
        Some("trace_label")
    );
    assert_eq!(cohorts.next_back().unwrap().len(), 1);
    assert!(cohorts.next().is_none());
}

#[test]
fn fanout_prefixes_retire_a_shared_resource_after_the_last_destination() {
    for arities in [vec![1], vec![2], vec![2, 1], vec![1, 2], vec![2, 1, 2, 1]] {
        let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
        let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
        let mut source = ProcessHeap::new_in_term_domain(&lease).unwrap();
        let drops = Arc::new(AtomicUsize::new(0));
        let resource =
            ResourceRef::from_erased(Arc::new(CountedResource(Arc::clone(&drops))), "fanout_test");
        let resource = install_resource(&mut source, &lease, resource);
        let arities = arities
            .into_iter()
            .map(|n| NonZeroUsize::new(n).unwrap())
            .collect::<Vec<_>>();
        let fanout = with_detach_scope(&mut source, |mut scope, retirement| {
            scope.detach_owned_term_fanout(&lease, &[resource, resource], &arities, retirement)
        })
            .unwrap();
        drop(source);
        assert_eq!(drops.load(Ordering::Relaxed), 0);
        for (index, cohort) in fanout.into_cohorts().enumerate() {
            assert_eq!(cohort.len(), arities[index].get());
            assert_eq!(drops.load(Ordering::Relaxed), 0);
            drop(cohort);
            assert_eq!(
                drops.load(Ordering::Relaxed),
                usize::from(index + 1 == arities.len())
            );
        }
    }
}

#[test]
fn reason_only_final_fanout_retains_the_shared_manifest_until_final_drop() {
    for arities in [vec![1], vec![2, 1]] {
        let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
        let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
        let mut source = ProcessHeap::new_in_term_domain(&lease).unwrap();
        let reason_drops = Arc::new(AtomicUsize::new(0));
        let label_drops = Arc::new(AtomicUsize::new(0));
        let reason = ResourceRef::from_erased(
            Arc::new(CountedResource(Arc::clone(&reason_drops))),
            "reason",
        );
        let label =
            ResourceRef::from_erased(Arc::new(CountedResource(Arc::clone(&label_drops))), "label");
        let plan = PreparedTermBuildPlan::build(0, |builder, _roots| {
            let reason = builder.resource(reason)?;
            let label = builder.resource(label)?;
            let tuple = builder.tuple(&[reason, label])?;
            builder.select_result(tuple)
        })
        .unwrap();
        let commit = source.with_term_scope(|mut scope| {
            scope
                .prepare_term_build(
                    &lease,
                    plan,
                    TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                    |_| -> Result<AtomIndex, Infallible> { unreachable!() },
                    |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                )
                .unwrap()
                .build()
                .unwrap()
        });
        let mut tuple = source.with_term_scope(|scope| scope.nil());
        commit.into_parts().0.publish_into(&mut tuple);
        let mut roots = [source.with_term_scope(|scope| scope.nil()); 2];
        source.with_term_scope(|mut scope| {
            for (index, root) in roots.iter_mut().enumerate() {
                assert!(
                    scope
                        .project_tuple_element_into(tuple, index, root)
                        .unwrap()
                );
            }
        });
        let arities = arities
            .into_iter()
            .map(|n| NonZeroUsize::new(n).unwrap())
            .collect::<Vec<_>>();
        let fanout = with_detach_scope(&mut source, |mut scope, retirement| {
            scope.detach_owned_term_fanout(&lease, &roots, &arities, retirement)
        })
            .unwrap();
        drop(source);
        for (index, cohort) in fanout.into_cohorts().enumerate() {
            assert_eq!(cohort.len(), arities[index].get());
            assert_eq!(reason_drops.load(Ordering::Relaxed), 0);
            assert_eq!(label_drops.load(Ordering::Relaxed), 0);
            drop(cohort);
            let expected = usize::from(index + 1 == arities.len());
            assert_eq!(reason_drops.load(Ordering::Relaxed), expected);
            assert_eq!(label_drops.load(Ordering::Relaxed), expected);
        }
    }
}

#[test]
#[ignore = "fixed-work fanout comparison"]
fn fanout_fixed_work() {
    let width = std::env::var("DREAM_GC_FANOUT_WIDTH").map_or(1, |v| v.parse::<usize>().unwrap());
    let destinations =
        std::env::var("DREAM_GC_FANOUT_DESTINATIONS").map_or(1, |v| v.parse::<usize>().unwrap());
    let final_arity =
        std::env::var("DREAM_GC_FANOUT_FINAL_ARITY").map_or(1, |v| v.parse::<usize>().unwrap());
    let iterations =
        std::env::var("DREAM_GC_FANOUT_ITERS").map_or(1000, |v| v.parse::<usize>().unwrap());
    assert!(width > 0 && destinations > 0 && iterations > 0);
    assert!(matches!(final_arity, 1 | 2));
    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let digest = fanout_workload(&lease, width, destinations, final_arity, iterations, None);
    println!(
        "width={width} destinations={destinations} final_arity={final_arity} iterations={iterations} work_digest={digest}"
    );
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "shared-domain threaded fanout comparison"]
fn fanout_threaded_fixed_work() {
    let destinations =
        std::env::var("DREAM_GC_FANOUT_DESTINATIONS").map_or(16, |v| v.parse::<usize>().unwrap());
    let final_arity =
        std::env::var("DREAM_GC_FANOUT_FINAL_ARITY").map_or(1, |v| v.parse::<usize>().unwrap());
    let iterations =
        std::env::var("DREAM_GC_FANOUT_ITERS").map_or(1000, |v| v.parse::<usize>().unwrap());
    assert!(destinations > 0 && iterations > 0 && matches!(final_arity, 1 | 2));
    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (owner, _lease) = runtime.claim_term_domain_owner().unwrap();
    let ready = std::sync::Barrier::new(2);
    let digest = std::thread::scope(|threads| {
        let workers = (0..2)
            .map(|worker| {
                let lease = owner.acquire_scheduler_lease().unwrap();
                let ready = &ready;
                threads.spawn(move || {
                    // Pin each simulated scheduler before fixture setup, rather
                    // than allowing both workers to migrate within the CPU set.
                    let task = std::fs::read_link("/proc/thread-self").unwrap();
                    let tid = task.file_name().unwrap();
                    let affinity = std::process::Command::new("taskset")
                        .args(["-pc", &(2 + worker).to_string()])
                        .arg(tid)
                        .output()
                        .unwrap();
                    assert!(affinity.status.success(), "{affinity:?}");
                    fanout_workload(
                        &lease,
                        128,
                        destinations,
                        final_arity,
                        iterations,
                        Some(ready),
                    )
                })
            })
            .collect::<Vec<_>>();
        workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .sum::<usize>()
    });
    println!(
        "workers=2 width=128 destinations={destinations} final_arity={final_arity} iterations={iterations} work_digest={digest}"
    );
}

fn fanout_workload(
    lease: &SchedulerTermLease,
    width: usize,
    destinations: usize,
    final_arity: usize,
    iterations: usize,
    ready: Option<&std::sync::Barrier>,
) -> usize {
    let mut source = ProcessHeap::new_in_term_domain(lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _roots| {
        let value = builder.small(73)?;
        let tuple = builder.tuple(&vec![value; width])?;
        builder.select_result(tuple)
    })
    .unwrap();
    let commit = source.with_term_scope(|mut scope| {
        scope
            .prepare_term_build(
                lease,
                plan,
                TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                |_| -> Result<AtomIndex, Infallible> { unreachable!() },
                |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
            )
            .unwrap()
            .build()
            .unwrap()
    });
    let mut compound = source.with_term_scope(|scope| scope.nil());
    commit.into_parts().0.publish_into(&mut compound);
    let trace =
        source.with_term_scope(|scope| scope.atom(&atom_registry::intern("fanout_trace")).unwrap());
    let roots = [compound, trace];
    let mut arities = (0..destinations)
        .map(|n| NonZeroUsize::new(1 + n % 2).unwrap())
        .collect::<Vec<_>>();
    *arities.last_mut().unwrap() = NonZeroUsize::new(final_arity).unwrap();
    // Verify role order and source contents outside the measured loop.
    let check = with_detach_scope(source, |mut scope, retirement| {
        scope.detach_owned_term_fanout(lease, &roots, &arities, retirement)
    })
        .unwrap();
    for (cohort, arity) in check.into_cohorts().zip(&arities) {
        assert_eq!(cohort.len(), arity.get());
        let mut roles = cohort.into_terms();
        assert!(roles.next().unwrap().as_portable_atom().is_none());
        if arity.get() == 2 {
            assert_eq!(
                roles.next().unwrap().as_portable_atom().unwrap().as_str(),
                "fanout_trace"
            );
        }
        assert!(roles.next().is_none());
    }
    source.with_term_scope(|mut scope| {
        scope
            .with_term_ref(compound, |tuple| {
                assert_eq!(tuple.tuple_arity().unwrap(), Some(width));
                for index in 0..width {
                    tuple
                        .with_tuple_element(index, |value| assert_eq!(value.as_small(), Some(73)))
                        .unwrap()
                        .unwrap();
                }
            })
            .unwrap();
    });
    if let Some(ready) = ready {
        ready.wait();
    }
    let mut digest = 0;
    for _ in 0..iterations {
        let fanout = with_detach_scope(source, |mut scope, retirement| {
            scope.detach_owned_term_fanout(lease, &roots, &arities, retirement)
        })
            .unwrap();
        let cohorts = fanout.into_cohorts();
        digest += cohorts.len();
        drop(std::hint::black_box(cohorts));
    }
    digest
}

#[test]
fn fanout_rejects_shape_before_detaching_the_source() {
    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut source = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let compound = install_compound(&mut source, &lease);
    let before = source.observation();
    let rejection = match with_detach_scope(&mut source, |mut scope, retirement| {
        scope.detach_owned_term_fanout(
            &lease,
            &[compound],
            &[NonZeroUsize::new(2).unwrap()],
            retirement,
        )
    }) {
        Ok(_) => panic!("an oversized destination prefix must reject"),
        Err(rejection) => rejection,
    };
    assert!(matches!(
        rejection,
        ProcessOwnedTermFanoutDetachFailure::DestinationArity {
            destination: 0,
            requested: 2,
            available: 1,
        }
    ));
    assert_eq!(source.observation(), before);
    source.with_term_scope(|mut scope| {
        scope
            .with_term_ref(compound, |term| {
                assert_eq!(term.tuple_arity().unwrap(), Some(1));
            })
            .unwrap();
    });
}

#[test]
fn replacement_fanout_rejects_empty_and_non_singular_schemas_with_source_intact() {
    let reason =
        dreamvm_term::OwnedTerm::portable_atom(atom_registry::intern("rust_panic").atom().clone());
    let failure = match fanout_replacement_owner_exit_reason(reason, &[]) {
        Ok(_) => panic!("the mandatory external destination cannot be absent"),
        Err(failure) => failure,
    };
    let (reason, rejection) = failure.into_parts();
    assert_eq!(
        rejection,
        ReplacementOwnerExitFanoutRejection::EmptyDestinations
    );
    assert_eq!(
        reason.as_portable_atom().map(|atom| atom.as_str()),
        Some("rust_panic")
    );

    let failure = match fanout_replacement_owner_exit_reason(
        reason,
        &[NonZeroUsize::new(1).unwrap(), NonZeroUsize::new(2).unwrap()],
    ) {
        Ok(_) => panic!("a singular replacement cannot fill a two-role cohort"),
        Err(failure) => failure,
    };
    let (reason, rejection) = failure.into_parts();
    assert_eq!(
        rejection,
        ReplacementOwnerExitFanoutRejection::DestinationArity {
            destination: 1,
            requested: 2,
        }
    );
    assert_eq!(
        reason.as_portable_atom().map(|atom| atom.as_str()),
        Some("rust_panic")
    );
    let one =
        fanout_replacement_owner_exit_reason(reason, &[NonZeroUsize::new(1).unwrap()]).unwrap();
    assert_eq!(one.into_cohorts().len(), 1);
}

#[test]
fn replacement_fanout_preserves_compound_aliases_for_one_and_many_destinations() {
    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut source = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let word = install_aliased_compound(&mut source, &lease);
    let reason = with_detach_scope(&mut source, |mut scope, retirement| {
        scope.detach_owned_term(&lease, word, retirement)
    })
        .result
        .unwrap();
    drop(source);

    let arities = [NonZeroUsize::new(1).unwrap(); 3];
    let fanout = fanout_replacement_owner_exit_reason(reason, &arities).unwrap();
    let mut cohorts = fanout.into_cohorts();
    assert_eq!(cohorts.len(), 3);
    for expected_remaining in [2, 1, 0] {
        let cohort = cohorts.next().unwrap();
        assert_eq!(cohort.len(), 1);
        let mut destination = ProcessHeap::new_in_term_domain(&lease).unwrap();
        let mut output = destination.with_term_scope(|scope| scope.nil());
        destination
            .with_term_scope(|mut scope| {
                scope
                    .prepare_same_vm_owned_term_cohort_install(
                        &lease,
                        cohort,
                        |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
                        core::slice::from_mut(&mut output),
                        |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                    )
                    .unwrap()
                    .install()
            })
            .unwrap();
        assert_aliased_compound(&mut destination, output);
        assert_eq!(cohorts.len(), expected_remaining);
    }
}

#[test]
fn replacement_fanout_shares_one_resource_owner_and_drops_it_once() {
    let drops = Arc::new(AtomicUsize::new(0));
    let resource = ResourceRef::from_erased(
        Arc::new(CountedResource(Arc::clone(&drops))),
        "dreamvm_gc::tests::CountedResource",
    );
    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut source = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let word = install_resource(&mut source, &lease, resource);
    let reason = with_detach_scope(&mut source, |mut scope, retirement| {
        scope.detach_owned_term(&lease, word, retirement)
    })
        .result
        .unwrap();
    drop(source);
    assert_eq!(drops.load(Ordering::Relaxed), 0);

    let arities = [NonZeroUsize::new(1).unwrap(); 3];
    let fanout = fanout_replacement_owner_exit_reason(reason, &arities).unwrap();
    let mut cohorts = fanout.into_cohorts();
    drop(cohorts.next().unwrap());
    assert_eq!(drops.load(Ordering::Relaxed), 0);
    drop(cohorts.next().unwrap());
    assert_eq!(drops.load(Ordering::Relaxed), 0);
    drop(cohorts.next().unwrap());
    assert_eq!(drops.load(Ordering::Relaxed), 1);
}
