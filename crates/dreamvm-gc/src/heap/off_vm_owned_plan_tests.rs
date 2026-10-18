use core::convert::Infallible;

use dreamvm_term::{
    PreparedTermBuildPlan, TermDomainOwner, VmIdentityDomain, VmIdentityRuntimeOwner,
};

use super::*;

fn lease() -> (VmIdentityRuntimeOwner, TermDomainOwner, SchedulerTermLease) {
    let vm = VmIdentityDomain::new();
    let runtime = VmIdentityRuntimeOwner::new(vm);
    let (owner, lease) = runtime
        .claim_term_domain_owner()
        .expect("one test runtime claims its term domain");
    (runtime, owner, lease)
}

#[test]
fn foreign_owned_role_is_terminal_instead_of_retry() {
    let (_source_runtime, _source_owner, source_lease) = lease();
    let source_plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let value = builder.small(42)?;
        let tuple = builder.tuple(&[value])?;
        builder.select_result(tuple)
    })
    .unwrap();
    let (source, _) = ProcessHeap::build_off_vm_owned_plan(&source_lease, source_plan, |atom| {
        Ok::<_, Infallible>(dreamvm_term::atom_registry::intern_atom(&atom))
    })
    .unwrap();
    let (_runtime, _owner, destination_lease) = lease();
    let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
        let value = builder.existing(roots.get(0).unwrap())?;
        builder.select_result(value)
    })
    .unwrap();
    let failure = ProcessHeap::build_off_vm_owned_plan_recoverable(
        &destination_lease,
        vec![source],
        plan,
        |atom| Ok::<_, Infallible>(dreamvm_term::atom_registry::intern_atom(&atom)),
    )
    .expect_err("foreign provenance cannot change on retry");
    assert!(matches!(
        failure,
        OffVmRecoverableOwnedTermBuildFailure::Fatal {
            retirement_incident: false,
        }
    ));
}

#[test]
fn zero_root_plan_publishes_only_canonical_owned_value() {
    let (_runtime, _owner, lease) = lease();
    let expected = dreamvm_term::atom_registry::intern("off_vm_owned_plan_ok")
        .atom()
        .clone();
    let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let result = builder.atom(expected.clone())?;
        builder.select_result(result)
    })
    .expect("the zero-root atom plan is bounded");

    let (owned, retirement_incident) =
        ProcessHeap::build_off_vm_owned_plan(&lease, plan, |_| -> Result<_, Infallible> {
            Ok(dreamvm_term::atom_registry::intern("off_vm_owned_plan_ok"))
        })
        .expect("the private empty owner builds and publishes once");

    assert_eq!(owned.as_portable_atom(), Some(&expected));
    assert!(!retirement_incident);
}

#[test]
fn local_root_plan_rejects_before_owner_commit() {
    let (_runtime, _owner, lease) = lease();
    let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
        let result = builder.existing(
            roots
                .get(0)
                .expect("the lexical plan owns its one local role"),
        )?;
        builder.select_result(result)
    })
    .expect("the lexical rooted plan is valid before destination admission");

    let failure =
        ProcessHeap::build_off_vm_owned_plan(&lease, plan, |_atom| -> Result<_, Infallible> {
            unreachable!("the rooted rejection resolves no atoms")
        })
        .expect_err("an off-VM transaction cannot admit a local owner role");

    assert!(matches!(
        failure,
        OffVmOwnedTermBuildFailure::Preparation(ProcessRegionTermBuildPreparationFailure::Plan(_))
    ));
    assert!(!failure.is_postcommit());
}
