//! Selected compound reason fixtures for socket-monitor ownership tests.

use core::convert::Infallible;

use dreamvm_gc::{ProcessHeap, Rootset};
use dreamvm_term::{
    AtomIndex, ExecutionWord, OwnedTerm, PreparedTermBuildPlan, SchedulerTermLease,
    TermBuildRootMap, TermDomainOwner, VmIdentityDomain, VmIdentityRuntimeOwner, atom_registry,
};

pub(crate) struct OwnedReasonDomain {
    _runtime: VmIdentityRuntimeOwner,
    _owner: TermDomainOwner,
    lease: SchedulerTermLease,
}

pub(crate) fn compound_reason() -> (OwnedTerm, OwnedReasonDomain) {
    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (owner, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut source = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let value = builder.small(73)?;
        let tuple = builder.tuple(&[value])?;
        builder.select_result(tuple)
    })
    .unwrap();
    let commit = source
        .with_term_scope(|mut scope| {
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
        })
        .unwrap();
    let mut word = source.with_term_scope(|scope| scope.nil());
    commit.into_parts().0.publish_into(&mut word);
    let owned = source
        .with_term_scope(|mut scope| scope.detach_owned_term(&lease, word))
        .unwrap();
    drop(source);
    (
        owned,
        OwnedReasonDomain {
            _runtime: runtime,
            _owner: owner,
            lease,
        },
    )
}

pub(crate) fn assert_compound_reason(domain: &OwnedReasonDomain, owned: OwnedTerm) {
    let mut destination = ProcessHeap::new_in_term_domain(&domain.lease).unwrap();
    let mut output: ExecutionWord = destination.with_term_scope(|scope| scope.nil());
    destination
        .with_term_scope(|mut scope| {
            scope
                .prepare_same_vm_owned_term_install(
                    &domain.lease,
                    owned,
                    |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
                    |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                )
                .unwrap()
                .install(&mut output)
        })
        .unwrap();
    destination.with_term_scope(|mut scope| {
        scope
            .with_term_ref(output, |term| {
                assert_eq!(term.tuple_arity().unwrap(), Some(1));
                term.with_tuple_element(0, |value| assert_eq!(value.as_small(), Some(73)))
                    .unwrap()
                    .unwrap();
            })
            .unwrap();
    });
}
