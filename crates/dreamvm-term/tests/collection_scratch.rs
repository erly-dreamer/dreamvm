//! Installed-provider census for the fitting collection workspace.
#![cfg(feature = "collection-lease-observation")]
#![forbid(unsafe_code)]

use dreamvm_term::{
    RegionSetCollectionKind, RegionSetGcScratch, RegionSetLiteralAreaFragmentSpan, RegionSetOwner,
    RegionSetSegmentState, VmIdentityDomain, VmIdentityRuntimeOwner, execution_word_proof,
};

#[global_allocator]
static ALLOCATOR: dreamvm_alloc::Allocator<std::alloc::System> = dreamvm_alloc::Allocator::system();

#[test]
fn warmed_fitting_minor_reuses_all_term_work_buffers() {
    // This covers std Vec/Box and allocator-aware buffers through the same
    // installed provider. The positive control catches an inert counter.
    let _observation = ALLOCATOR.observe_global().unwrap();
    let before = dreamvm_alloc::thread_allocations();
    let positive = std::hint::black_box(vec![7_u8; 1024]);
    let after = dreamvm_alloc::thread_allocations();
    assert!(after > before);
    drop(positive);

    let mut direct = allocator_api2::vec::Vec::<u8, _>::new_in(dreamvm_alloc::capture_allocator());
    let before = dreamvm_alloc::thread_allocations();
    direct.try_reserve_exact(1024).unwrap();
    assert!(dreamvm_alloc::thread_allocations() > before);
    drop(direct);

    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut owner = RegionSetOwner::new_empty(&lease).unwrap();
    let mut scratch = RegionSetGcScratch::default();
    let fragments: Box<[RegionSetLiteralAreaFragmentSpan]> = Box::new([]);
    owner
        .compact_stopped_roots_with_scratch(
            &lease,
            RegionSetCollectionKind::Full,
            &mut [],
            None,
            &fragments,
            None,
            |_| true,
            |_| 128,
            &mut scratch,
        )
        .unwrap()
        .unwrap();

    let mut state = RegionSetSegmentState::default();
    let mut roots = [execution_word_proof().nil(); 2];
    roots[0] = owner
        .open_segment(&mut state)
        .with_young_cursor(|cursor| {
            cursor.alloc_tuple_from_slice(&[execution_word_proof().small(11).unwrap()])
        })
        .unwrap()
        .unwrap()
        .0;
    // Age and promote the retained tuple before the measured churn.
    for _ in 0..2 {
        owner
            .compact_stopped_roots_with_scratch(
                &lease,
                RegionSetCollectionKind::Minor,
                &mut roots,
                None,
                &fragments,
                None,
                |_| true,
                |_| 128,
                &mut scratch,
            )
            .unwrap()
            .unwrap();
    }
    let old = roots[0];
    let mut measured_allocations = 0;
    for n in 0..108 {
        roots[1] = owner
            .open_segment(&mut state)
            .with_young_cursor(|cursor| {
                cursor.alloc_tuple_from_slice(&[execution_word_proof().small(n).unwrap()])
            })
            .unwrap()
            .unwrap()
            .0;
        let before = dreamvm_alloc::thread_allocations();
        let result = owner.compact_stopped_roots_with_scratch(
            &lease,
            RegionSetCollectionKind::Minor,
            &mut roots,
            None,
            &fragments,
            None,
            |_| true,
            |_| 128,
            &mut scratch,
        );
        let allocations = dreamvm_alloc::thread_allocations() - before;
        result.unwrap().unwrap();
        assert_eq!(roots[0], old);
        owner
            .with_owner_term_ref(roots[1], |tuple| {
                assert_eq!(
                    tuple
                        .with_tuple_element(0, |field| field.as_small())
                        .unwrap(),
                    Some(Some(n))
                );
            })
            .unwrap();
        if n >= 8 {
            measured_allocations += allocations;
        }
    }
    assert_eq!(
        measured_allocations, 0,
        "allocations across fitting warmed Minor collections"
    );
}
