//! Exact process-value to immutable-owner detachment coverage.

use core::convert::Infallible;

use dreamvm_gc::{
    ProcessHeap, ProcessOwnedTermCohortDetachCancellation,
    ProcessOwnedTermCohortDetachFailure, ProcessOwnedTermDetachFailure, ProcessTermScope, Rootset,
};
use dreamvm_term::{
    AtomIndex, ExecutionWord, PreparedTermBuildPlan, SchedulerTermLease, TermBuildRootMap,
    VmIdentityDomain, VmIdentityRuntimeOwner, atom_registry,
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

fn install_aliased_compound(heap: &mut ProcessHeap, lease: &SchedulerTermLease) -> ExecutionWord {
    let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let value = builder.small(73)?;
        let nil = builder.nil()?;
        let shared = builder.cons(value, nil)?;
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
                let aliases = tuple
                    .with_tuple_element(0, |left| {
                        left.with_cons(|head, tail| {
                            assert_eq!(head.as_small(), Some(73));
                            assert!(tail.is_nil());
                        })
                        .unwrap()
                        .expect("the shared child is a cons");
                        tuple
                            .with_tuple_element(1, |right| left.exact_equal(&right).unwrap())
                            .unwrap()
                            .unwrap()
                    })
                    .unwrap()
                    .unwrap();
                assert!(aliases, "both tuple roles retain the shared subgraph");
            })
            .unwrap();
    });
}

#[test]
fn process_detach_preserves_exit_sentinel_as_portable_atom() {
    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let kill: AtomIndex = atom_registry::intern("kill");
    let word = heap.with_term_scope(|scope| scope.atom(&kill).unwrap());

    let owned = with_detach_scope(&mut heap, |mut scope, retirement| {
        scope.detach_owned_term(&lease, word, retirement)
    })
        .result
        .unwrap();

    assert_eq!(owned.as_portable_atom(), Some(kill.atom()));
    heap.with_term_scope(|mut scope| {
        scope
            .with_term_ref(word, |term| {
                assert_eq!(term.as_atom().unwrap().unwrap().as_str(), "kill");
            })
            .unwrap();
    });
}

#[test]
fn process_detach_copies_one_compound_backing_and_preserves_aliases() {
    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut source = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let word = install_aliased_compound(&mut source, &lease);

    let owned = with_detach_scope(&mut source, |mut scope, retirement| {
        scope.detach_owned_term(&lease, word, retirement)
    })
        .result
        .unwrap();
    assert_aliased_compound(&mut source, word);

    let mut destination = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let mut output = destination.with_term_scope(|scope| scope.nil());
    destination
        .with_term_scope(|mut scope| {
            scope
                .prepare_same_vm_owned_term_install(
                    &lease,
                    owned,
                    |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
                    |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                )
                .unwrap()
                .install(&mut output)
        })
        .unwrap();
    assert_aliased_compound(&mut destination, output);
}

#[test]
fn compound_detach_domain_rejection_rolls_back_source_and_can_retry() {
    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let foreign_runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_foreign_domain, foreign_lease) = foreign_runtime.claim_term_domain_owner().unwrap();
    let mut source = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let word = install_aliased_compound(&mut source, &lease);
    let before = source.observation();

    let failure = with_detach_scope(&mut source, |mut scope, retirement| {
        scope.detach_owned_term(&foreign_lease, word, retirement)
    })
        .result
        .unwrap_err();
    assert!(matches!(
        failure,
        ProcessOwnedTermDetachFailure::Cohort(ProcessOwnedTermCohortDetachFailure::Fragment(_))
    ));
    assert_eq!(source.observation(), before);
    assert_aliased_compound(&mut source, word);

    let owned = with_detach_scope(&mut source, |mut scope, retirement| {
        scope.detach_owned_term(&lease, word, retirement)
    })
        .result
        .unwrap();
    drop(owned);
    assert_aliased_compound(&mut source, word);
}

#[test]
fn process_detach_empty_tuple_preserves_single_and_cohort_shape() {
    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let root = dreamvm_term::execution_word_proof().empty_tuple();
    let single = with_detach_scope(&mut heap, |mut scope, retirement| {
        scope.detach_owned_term(&lease, root, retirement)
    })
        .result
        .unwrap();
    let cohort = with_detach_scope(&mut heap, |mut scope, retirement| {
        scope.detach_owned_term_cohort(&lease, &[root, root], retirement)
    })
        .result
        .unwrap();
    for owned in std::iter::once(single).chain(cohort.into_terms()) {
        let mut shape = dreamvm_term::OwnedTermExactCompareWorkspace::for_container_shape(
            owned,
            Default::default(),
        );
        loop {
            match shape
                .resume_container_shape(1)
                .unwrap_or_else(|_| panic!("detached empty tuple must remain readable"))
            {
                dreamvm_term::OwnedTermContainerShapeProgress::Pending { .. } => {}
                dreamvm_term::OwnedTermContainerShapeProgress::Ready { shape, .. } => {
                    assert_eq!(
                        shape,
                        dreamvm_term::OwnedTermContainerShape::Tuple { arity: 0 }
                    );
                    break;
                }
            }
        }
    }
}
