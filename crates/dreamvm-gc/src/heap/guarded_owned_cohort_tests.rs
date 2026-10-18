use core::convert::Infallible;

use dreamvm_term::{OwnedTerm, OwnedTermCohort, VmIdentityDomain, VmIdentityRuntimeOwner};

use super::*;

fn portable_small(value: i64) -> Option<OwnedTermCohort> {
    Some(
        OwnedTermCohort::new(vec![OwnedTerm::portable_small(value).unwrap()])
            .expect("one portable immediate is a valid cohort"),
    )
}

fn portable_batch() -> Option<Vec<OwnedTerm>> {
    Some(vec![
        OwnedTerm::portable_small(17).unwrap(),
        OwnedTerm::portable_small(29).unwrap(),
    ])
}

#[test]
fn guarded_source_survives_admission_and_scratch_rejection_then_moves_once() {
    let vm = VmIdentityDomain::new();
    let runtime = VmIdentityRuntimeOwner::new(vm);
    let (_owner, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let mut output = heap.with_term_scope(|scope| scope.nil());

    let mut admission_rejected = portable_small(17);
    let failure = heap.with_term_scope(|mut scope| {
        match scope.prepare_guarded_owned_term_cohort_install(
            &lease,
            &mut admission_rejected,
            |_| -> Result<AtomIndex, Infallible> {
                unreachable!("a portable small resolves no atom")
            },
            core::slice::from_mut(&mut output),
            |_admission| Err::<Rootset<'_>, _>("holder unavailable"),
        ) {
            Ok(_) => panic!("the rejected holder cannot prepare an installer"),
            Err(failure) => failure,
        }
    });
    assert!(matches!(
        failure,
        ProcessRegionOwnedTermCohortInstallPreparationFailure::Inventory("holder unavailable")
    ));
    assert!(admission_rejected.is_some());

    let mut scratch_rejected = portable_small(17);
    FAIL_NEXT_GUARDED_ROOT_SCRATCH.with(|fail| fail.set(true));
    let failure = heap.with_term_scope(|mut scope| {
        match scope.prepare_guarded_owned_term_cohort_install(
            &lease,
            &mut scratch_rejected,
            |_| -> Result<AtomIndex, Infallible> {
                unreachable!("a portable small resolves no atom")
            },
            core::slice::from_mut(&mut output),
            |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
        ) {
            Ok(_) => panic!("the rejected scratch cannot prepare an installer"),
            Err(failure) => failure,
        }
    });
    assert!(matches!(
        failure,
        ProcessRegionOwnedTermCohortInstallPreparationFailure::RootScratchAllocationFailure
    ));
    assert!(scratch_rejected.is_some());

    let installed = heap.with_term_scope(|mut scope| {
        let installer = scope
            .prepare_guarded_owned_term_cohort_install(
                &lease,
                &mut scratch_rejected,
                |_| -> Result<AtomIndex, Infallible> {
                    unreachable!("a portable small resolves no atom")
                },
                core::slice::from_mut(&mut output),
                |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
            )
            .expect("the admitted retry prepares once");
        assert!(scratch_rejected.is_none());
        installer.install()
    });
    assert!(installed.is_ok());
    assert_eq!(
        heap.with_term_scope(|mut scope| {
            scope.with_term_ref(output, |term| term.as_small()).unwrap()
        }),
        Some(17)
    );
}

#[test]
fn guarded_batch_survives_admission_and_scratch_rejection_then_moves_once() {
    let vm = VmIdentityDomain::new();
    let runtime = VmIdentityRuntimeOwner::new(vm);
    let (_owner, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let mut outputs = heap.with_term_scope(|scope| [scope.nil(), scope.nil()]);

    let mut admission_rejected = portable_batch();
    let failure = heap.with_term_scope(|mut scope| {
        match scope.prepare_guarded_owned_term_import_batch_install(
            &lease,
            &mut admission_rejected,
            |_| -> Result<AtomIndex, Infallible> {
                unreachable!("portable smalls resolve no atoms")
            },
            &mut outputs,
            |_admission| Err::<Rootset<'_>, _>("holder unavailable"),
        ) {
            Ok(_) => panic!("the rejected holder cannot prepare an installer"),
            Err(failure) => failure,
        }
    });
    assert!(matches!(
        failure,
        ProcessRegionOwnedTermImportBatchInstallPreparationFailure::Inventory("holder unavailable")
    ));
    assert_eq!(admission_rejected.as_ref().map(Vec::len), Some(2));

    let mut scratch_rejected = portable_batch();
    FAIL_NEXT_GUARDED_ROOT_SCRATCH.with(|fail| fail.set(true));
    let failure = heap.with_term_scope(|mut scope| {
        match scope.prepare_guarded_owned_term_import_batch_install(
            &lease,
            &mut scratch_rejected,
            |_| -> Result<AtomIndex, Infallible> {
                unreachable!("portable smalls resolve no atoms")
            },
            &mut outputs,
            |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
        ) {
            Ok(_) => panic!("the rejected scratch cannot prepare an installer"),
            Err(failure) => failure,
        }
    });
    assert!(matches!(
        failure,
        ProcessRegionOwnedTermImportBatchInstallPreparationFailure::RootScratchAllocationFailure
    ));
    assert_eq!(scratch_rejected.as_ref().map(Vec::len), Some(2));

    let installed = heap.with_term_scope(|mut scope| {
        let installer = scope
            .prepare_guarded_owned_term_import_batch_install(
                &lease,
                &mut scratch_rejected,
                |_| -> Result<AtomIndex, Infallible> {
                    unreachable!("portable smalls resolve no atoms")
                },
                &mut outputs,
                |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
            )
            .expect("the admitted retry prepares once");
        assert!(scratch_rejected.is_none());
        installer.install_import_batch()
    });
    assert!(installed.is_ok());
    assert_eq!(
        heap.with_term_scope(|mut scope| {
            [
                scope
                    .with_term_ref(outputs[0], |term| term.as_small())
                    .unwrap(),
                scope
                    .with_term_ref(outputs[1], |term| term.as_small())
                    .unwrap(),
            ]
        }),
        [Some(17), Some(29)]
    );
}
