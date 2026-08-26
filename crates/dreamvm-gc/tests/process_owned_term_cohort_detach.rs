//! Atomic process-owned cohort detachment coverage.

#![cfg(feature = "term-heap-kernel-migration")]

use core::convert::Infallible;

use dreamvm_gc::{ProcessHeap, ProcessOwnedTermCohortDetachFailure, Rootset};
use dreamvm_term::{
    AtomIndex, PreparedTermBuildPlan, TermBuildRootMap, VmIdentityDomain, VmIdentityRuntimeOwner,
    atom_registry,
};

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

    let cohort = source
        .with_term_scope(|mut scope| scope.detach_owned_term_cohort(&lease, &roots))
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
    let rejection = heap
        .with_term_scope(|mut scope| scope.detach_owned_term_cohort(&lease, &[]))
        .unwrap_err();
    assert!(matches!(
        rejection,
        ProcessOwnedTermCohortDetachFailure::Empty
    ));
    assert_eq!(heap.observation(), before);
}
