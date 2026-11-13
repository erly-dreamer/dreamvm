//! Installed-provider census for the fitting collection workspace.
#![cfg(feature = "collection-lease-observation")]
#![forbid(unsafe_code)]

use dreamvm_term::{
    AtomIndex, CanonicalMapBuildBudget, PreparedTermBuildPlan, RegionSetCollectionKind,
    RegionSetFragmentInstallVHeapBase, RegionSetGcScratch, RegionSetLiteralAreaFragmentSpan,
    RegionSetOwner, RegionSetSegmentState, TermBuildRootMap, VmIdentityDomain,
    VmIdentityRuntimeOwner, execution_word_proof,
};

#[global_allocator]
static ALLOCATOR: dreamvm_alloc::Allocator<std::alloc::System> = dreamvm_alloc::Allocator::system();

#[test]
fn warmed_fitting_tuple_minor_reuses_term_work_buffers() {
    check_warmed_minor(false);
}

#[test]
fn warmed_fitting_hamt_minor_reuses_term_work_buffers() {
    check_warmed_minor(true);
}

fn check_warmed_minor(hamt: bool) {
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
    let floor = if hamt { 1024 } else { 128 };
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
            |_| floor,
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
                |_| floor,
                &mut scratch,
            )
            .unwrap()
            .unwrap();
    }
    let mut measured_allocations = 0;
    for n in 0..108 {
        if hamt {
            let plan = PreparedTermBuildPlan::build(roots.len(), |builder, _| {
                let mut pairs = Vec::with_capacity(33);
                for key in 0..33 {
                    pairs.push((builder.small(key)?, builder.small(key + n)?));
                }
                let map = builder.canonical_map(
                    &pairs,
                    CanonicalMapBuildBudget::new(33, 2000, 100_000, 1024 * 1024),
                )?;
                builder.select_result(map)
            })
            .unwrap()
            .prepare_same_vm_process_term_build(
                |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                TermBuildRootMap::from_complete_inventory_ordinals(roots.len(), Box::new([0, 1]))
                    .unwrap(),
            )
            .unwrap();
            let mut commit = owner
                .install_prepared_term_build(
                    &lease,
                    Box::new(roots),
                    RegionSetFragmentInstallVHeapBase::default(),
                    plan,
                )
                .unwrap();
            if let Some(rewritten) = commit.rewritten_existing_roots.take() {
                roots.copy_from_slice(&rewritten);
            }
            roots[1] = commit.exported_root;
        } else {
            roots[1] = owner
                .open_segment(&mut state)
                .with_young_cursor(|cursor| {
                    cursor.alloc_tuple_from_slice(&[execution_word_proof().small(n).unwrap()])
                })
                .unwrap()
                .unwrap()
                .0;
        }
        // Construction has its own moving fallback; the address invariant
        // below belongs to the collection being counted.
        let old_before_gc = roots[0];
        let before = dreamvm_alloc::thread_allocations();
        let result = owner.compact_stopped_roots_with_scratch(
            &lease,
            RegionSetCollectionKind::Minor,
            &mut roots,
            None,
            &fragments,
            None,
            |_| true,
            |_| floor,
            &mut scratch,
        );
        let allocations = dreamvm_alloc::thread_allocations() - before;
        let committed = result.unwrap().unwrap();
        if hamt {
            assert!(
                committed.report.reachable_young_objects > 2,
                "the map fixture must exercise private HAMT allocations"
            );
        }
        assert_eq!(roots[0], old_before_gc);
        owner
            .with_owner_term_ref(roots[0], |tuple| {
                assert_eq!(
                    tuple
                        .with_tuple_element(0, |field| field.as_small())
                        .unwrap(),
                    Some(Some(11))
                );
            })
            .unwrap();
        owner
            .with_owner_term_ref(roots[1], |tuple| {
                if hamt {
                    let mut keys = 0_u64;
                    assert_eq!(
                        tuple
                            .visit_map_entries(|key, value| {
                                let key = key.as_small().unwrap();
                                assert!((0..33).contains(&key));
                                assert_eq!(value.as_small(), Some(key + n));
                                keys |= 1_u64 << key;
                                true
                            })
                            .unwrap(),
                        Some(33)
                    );
                    assert_eq!(keys, (1_u64 << 33) - 1);
                } else {
                    assert_eq!(
                        tuple
                            .with_tuple_element(0, |field| field.as_small())
                            .unwrap(),
                        Some(Some(n))
                    );
                }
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
