//! Focused authority evidence for destination-built resident exceptions.

#![cfg(feature = "term-heap-kernel-migration")]

use dreamvm_error::{Class, ExceptionFlags, ResidentExceptionInstallMetadata, StackTrace};
use dreamvm_gc::{ProcessHeap, Rootset};
use dreamvm_term::{
    AtomIndex, PreparedTermBuildPlan, TermBuildRootMap, VmIdentityDomain, VmIdentityRuntimeOwner,
};

#[test]
fn fresh_exception_build_rewrites_complete_roots_and_publishes_one_owned_reason() {
    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let mut live_root = heap.with_term_scope(|scope| scope.nil());

    let seed = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let value = builder.small(11)?;
        let built = builder.tuple(&[value])?;
        builder.select_result(built)
    })
    .unwrap();
    let seed_commit = heap
        .with_term_scope(|mut scope| {
            scope
                .prepare_term_build(
                    &lease,
                    seed,
                    TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                    |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                    |_admission| Ok::<_, core::convert::Infallible>(Rootset::with_capacity(0)),
                )
                .unwrap()
                .build()
        })
        .unwrap();
    seed_commit.into_parts().0.publish_into(&mut live_root);

    let stale_root = live_root;
    let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let detail = builder.small(29)?;
        let reason = builder.tuple(&[detail])?;
        builder.select_result(reason)
    })
    .unwrap();
    let policy_before = heap.observation();
    let commit = heap
        .with_term_scope(|mut scope| {
            scope
                .prepare_term_build(
                    &lease,
                    plan,
                    TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([])).unwrap(),
                    |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                    |admission| {
                        admission.admit(live_root).unwrap();
                        let mut roots = Rootset::with_capacity(1);
                        roots.push(&mut live_root);
                        Ok::<_, core::convert::Infallible>(roots)
                    },
                )
                .unwrap()
                .build()
        })
        .unwrap();
    let (built, _objects, _words, retirement_incident) = commit.into_parts();
    assert!(!retirement_incident);
    let owner_nil = heap.with_term_scope(|scope| scope.nil());
    let mut exception = built.into_fresh_resident_exception(
        ResidentExceptionInstallMetadata::fresh_reason(Class::Error),
        owner_nil,
    );
    assert_eq!(exception.class(), Class::Error);
    assert_eq!(
        exception.flags().bits(),
        ExceptionFlags::FLAG_SAVETRACE | ExceptionFlags::FLAG_LOG
    );
    assert_eq!(exception.stack_trace(), &StackTrace::empty());
    assert_eq!(exception.term_root_count(), 1);

    let mut reason = None;
    exception.visit_term_roots_mut(|role, slot| {
        assert_eq!(role, dreamvm_error::OwnedExceptionTermRole::Value);
        assert!(reason.replace(*slot).is_none());
    });
    let reason = reason.expect("fresh exception publishes one reason role");

    heap.with_term_scope(|mut scope| {
        assert!(scope.with_term_ref(stale_root, |_| ()).is_err());
        scope.with_term_ref(live_root, |_| ()).unwrap();
        scope
            .with_term_ref(reason, |tuple| {
                assert_eq!(tuple.tuple_arity().unwrap(), Some(1));
                tuple
                    .with_tuple_element(0, |detail| assert_eq!(detail.as_small(), Some(29)))
                    .unwrap()
                    .unwrap();
            })
            .unwrap();
    });
    let policy_after = heap.observation();
    assert_eq!(policy_after.bin_vheap, policy_before.bin_vheap);
    assert_eq!(policy_after.bin_old_vheap, policy_before.bin_old_vheap);
    assert_eq!(policy_after.bin_vheap_size, policy_before.bin_vheap_size);
    assert_eq!(
        policy_after.bin_old_vheap_size,
        policy_before.bin_old_vheap_size
    );
    assert_eq!(
        policy_after.min_bin_vheap_size,
        policy_before.min_bin_vheap_size
    );

    let stable_root = live_root;
    let stable_reason = reason;
    let stable_policy = heap.observation();
    let rejected = PreparedTermBuildPlan::build(0, |builder, _roots| {
        let value = builder.small(31)?;
        builder.select_result(value)
    })
    .unwrap();
    let wrong_map = TermBuildRootMap::from_complete_inventory_ordinals(2, Box::new([0])).unwrap();
    let failure = heap.with_term_scope(|mut scope| {
        match scope.prepare_term_build(
            &lease,
            rejected,
            wrong_map,
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            |_admission| -> Result<Rootset<'_>, core::convert::Infallible> {
                unreachable!("root-map rejection precedes inventory admission")
            },
        ) {
            Ok(_) => panic!("a fresh exception plan cannot admit local roots"),
            Err(failure) => failure,
        }
    });
    assert!(matches!(
        failure,
        dreamvm_gc::ProcessRegionTermBuildPreparationFailure::Plan(
            dreamvm_term::TermBuildPlanPreparationRejection::RootMapArity {
                expected: 0,
                observed: 1,
            }
        )
    ));
    assert_eq!(live_root, stable_root);
    assert_eq!(reason, stable_reason);
    assert_eq!(heap.observation(), stable_policy);
}
