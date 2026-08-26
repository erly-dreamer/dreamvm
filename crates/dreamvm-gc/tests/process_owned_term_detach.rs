//! Exact process-value to immutable-owner detachment coverage.

#![cfg(feature = "term-heap-kernel-migration")]

use core::convert::Infallible;

use dreamvm_gc::{ProcessHeap, ProcessOwnedTermDetachFailure, Rootset};
use dreamvm_term::{
    AtomIndex, ExecutionWord, PreparedTermBuildPlan, SchedulerTermLease, TermBuildRootMap,
    VmIdentityDomain, VmIdentityRuntimeOwner, atom_registry,
};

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

    let owned = heap
        .with_term_scope(|mut scope| scope.detach_owned_term(&lease, word))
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

    let owned = source
        .with_term_scope(|mut scope| scope.detach_owned_term(&lease, word))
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

    let failure = source
        .with_term_scope(|mut scope| scope.detach_owned_term(&foreign_lease, word))
        .unwrap_err();
    assert!(matches!(
        failure,
        ProcessOwnedTermDetachFailure::Fragment(_)
    ));
    assert_eq!(source.observation(), before);
    assert_aliased_compound(&mut source, word);

    let owned = source
        .with_term_scope(|mut scope| scope.detach_owned_term(&lease, word))
        .unwrap();
    drop(owned);
    assert_aliased_compound(&mut source, word);
}
