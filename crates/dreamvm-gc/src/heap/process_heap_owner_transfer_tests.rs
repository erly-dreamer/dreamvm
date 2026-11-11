use super::*;
use dreamvm_term::{VmIdentityDomain, VmIdentityRuntimeOwner};

#[test]
fn refused_target_install_returns_exact_original_heap_without_new_admission() {
    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (owner, source_lease) = runtime.claim_term_domain_owner().unwrap();
    let target_lease = owner.acquire_scheduler_lease().unwrap();
    let heap = ProcessHeap::new_in_term_domain(&source_lease).unwrap();
    let original = heap.region_set.root_scan_identity(&source_lease).unwrap();
    let transfer = heap
        .prepare_owner_transfer(&source_lease, |_| Ok::<_, ()>(()))
        .unwrap_or_else(|_| panic!("the intact empty source inventory admits"));
    let transfer = std::thread::spawn(move || {
        let (heap, receipt) = transfer
            .install(&target_lease)
            .unwrap_or_else(|_| panic!("the exact heap installs for target preflight"));
        let sibling = ProcessHeap::new_in_term_domain(&target_lease).unwrap();
        let (error, sibling, receipt) = match receipt.undo_install(sibling, &target_lease) {
            Err(refusal) => refusal,
            Ok(_) => panic!("an unrelated heap cannot join original flight custody"),
        };
        assert!(matches!(
            error,
            ProcessHeapOwnerTransferFailure::PublicationChanged
        ));
        drop(sibling);
        receipt
            .undo_install(heap, &target_lease)
            .unwrap_or_else(|_| panic!("refused target preflight returns original custody"))
    })
    .join()
    .unwrap();
    let (mut heap, receipt) = transfer
        .install(&source_lease)
        .unwrap_or_else(|_| panic!("original heap returns to its source seat"));
    heap.with_term_scope(|scope| receipt.validate(&scope, &source_lease).unwrap());
    assert!(original.same_publication(&heap.region_set.root_scan_identity(&source_lease).unwrap()));
    drop(receipt);
}

#[test]
fn original_heap_transfer_retains_refusals_and_joins_only_same_publication() {
    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (owner, lease) = runtime.claim_term_domain_owner().unwrap();
    let foreign_runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_foreign_owner, foreign_lease) = foreign_runtime.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let root = heap.with_term_scope(|scope| scope.nil());
    let original = heap.region_set.root_scan_identity(&lease).unwrap();

    let (error, heap) = match heap.prepare_owner_transfer(&foreign_lease, |_| Ok::<_, ()>(())) {
        Err(refusal) => refusal,
        Ok(_) => panic!("a foreign lease cannot withdraw the original heap"),
    };
    assert!(matches!(
        error,
        ProcessHeapOwnerTransferFailure::TermDomain(_)
    ));
    let (error, heap) = match heap.prepare_owner_transfer(&lease, |_| Err("unsealed holder")) {
        Err(refusal) => refusal,
        Ok(_) => panic!("failed complete inventory admission must retain the heap"),
    };
    assert!(matches!(
        error,
        ProcessHeapOwnerTransferFailure::Inventory("unsealed holder")
    ));
    assert!(original.same_publication(&heap.region_set.root_scan_identity(&lease).unwrap()));

    let transfer = heap
        .prepare_owner_transfer(&lease, |admission| admission.admit(root).map(|_| ()))
        .unwrap_or_else(|_| panic!("the original nil root qualifies"));
    let transfer = match transfer.install(&foreign_lease) {
        Err((ProcessHeapOwnerTransferFailure::TermDomain(_), transfer)) => transfer,
        _ => panic!("foreign installation must return intact custody"),
    };
    let worker_lease = owner.acquire_scheduler_lease().unwrap();
    let heap = std::thread::spawn(move || {
        let (mut heap, receipt) = transfer
            .install(&worker_lease)
            .unwrap_or_else(|_| panic!("the original heap installs on its destination"));
        let mut sibling = ProcessHeap::new_in_term_domain(&worker_lease).unwrap();
        sibling.with_term_scope(|scope| {
            assert!(matches!(
                receipt.validate(&scope, &worker_lease),
                Err(ProcessHeapOwnerTransferFailure::PublicationChanged)
            ));
        });
        heap.with_term_scope(|scope| receipt.validate(&scope, &worker_lease).unwrap());
        drop(receipt);
        heap
    })
    .join()
    .unwrap();
    assert!(original.same_publication(&heap.region_set.root_scan_identity(&lease).unwrap()));
    drop(heap);
}

#[test]
fn encode_fence_refuses_direct_and_scoped_collection_before_inventory() {
    use core::num::NonZeroU64;
    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_owner, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let original = heap.region_set.root_scan_identity(&lease).unwrap();
    let before = heap.observation();
    let serial = NonZeroU64::new(1).unwrap();
    let claim = heap.with_term_scope(|mut scope| scope.arm_encode_fence(&lease, serial).unwrap());
    for kind in [
        RegionSetCollectionKind::Minor,
        RegionSetCollectionKind::Full,
    ] {
        let result = heap.collect_with_region_root_inventory(&lease, kind, |_| -> Result<_, ()> {
            panic!("a fenced direct collection must not enumerate or rewrite roots")
        });
        assert!(matches!(
            result,
            Err(ProcessRegionCollectionFailure::Collection(
                RegionSetCollectionRejection::EncodeFenced
            ))
        ));
        heap.with_term_scope(|mut scope| {
            let result =
                scope.collect_with_region_root_inventory(&lease, kind, |_| -> Result<_, ()> {
                    panic!("a fenced scoped collection must not enumerate or rewrite roots")
                });
            assert!(matches!(
                result,
                Err(ProcessRegionCollectionFailure::Collection(
                    RegionSetCollectionRejection::EncodeFenced
                ))
            ));
        });
    }
    let tail = dreamvm_term::OwnedBitstringBytes::try_from_vec(vec![0x5a], 8).unwrap();
    heap.with_term_scope(|mut scope| {
        let invalid_writer = scope.nil();
        assert_eq!(
            scope.finish_active_writable_tail(invalid_writer, 0, &tail),
            Err(dreamvm_term::RegionSetWritableTailFinishRejection::EncodeFenced),
            "fence admission precedes writer lookup and suffix mutation"
        );
    });
    let mut retained_tail = Some(tail);
    heap.with_term_scope(|mut scope| {
        let result = scope.prepare_active_writable_append(
            &lease,
            0,
            &mut retained_tail,
            dreamvm_term::RegionSetWritableAppendMode::Checked,
            |_| -> Result<_, ()> {
                panic!("fenced append must not enumerate roots or take its payload")
            },
        );
        assert!(matches!(
            result,
            Err(ProcessRegionWritableAppendPreparationFailure::EncodeFenced)
        ));
    });
    let tail = retained_tail.expect("fence refusal retains the exact original suffix");
    assert_eq!(tail.bit_len(), 8);
    assert_eq!(tail.bytes(), &[0x5a]);
    assert_eq!(heap.observation(), before);
    assert!(original.same_publication(&heap.region_set.root_scan_identity(&lease).unwrap()));
    heap.with_term_scope(|mut scope| scope.release_encode_fence(&lease, serial, &claim).unwrap());
    assert!(!heap.is_encode_fenced());
}

#[test]
fn encode_fence_preserves_guarded_sources_and_fitting_destination() {
    use core::{convert::Infallible, num::NonZeroU64};
    use dreamvm_term::{OwnedTerm, PreparedTermBuildPlan};

    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_owner, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let before = heap.observation();
    let serial = NonZeroU64::new(1).unwrap();
    let claim = heap.with_term_scope(|mut scope| scope.arm_encode_fence(&lease, serial).unwrap());
    let mut owned = Some(vec![OwnedTerm::portable_small(17).unwrap()]);
    let original_source = owned.as_ref().unwrap().as_ptr();
    let mut plan = Some(
        PreparedTermBuildPlan::build(1, |builder, roots| {
            let source = builder.existing(roots.get(0).unwrap())?;
            builder.select_result(source)
        })
        .unwrap(),
    );
    heap.with_term_scope(|mut scope| {
        let nil = scope.nil();
        assert_eq!(
            scope.with_young_cursor(|c| c.alloc_cons(nil, nil)),
            Err(RegionSetTermBuildRejection::EncodeFenced)
        );
        assert_eq!(
            scope.with_young_cursor(|c| c.alloc_tuple_from_slice(&[nil])),
            Err(RegionSetTermBuildRejection::EncodeFenced)
        );
        let fragment = scope.prepare_fragment_root_install(&lease, |_| -> Result<_, ()> {
            panic!("fenced fragment preparation cannot enumerate roots")
        });
        assert!(matches!(
            fragment,
            Err(ProcessRegionFragmentInstallPreparationFailure::EncodeFenced)
        ));
    });
    heap.with_term_scope(|mut scope| {
        let guarded = scope.prepare_guarded_owned_term_term_build(
            &lease,
            &mut owned,
            &mut plan,
            |_atom| -> Result<AtomIndex, Infallible> {
                panic!("fenced preparation cannot resolve atoms")
            },
            |_| -> Result<_, ()> { panic!("fenced preparation cannot enumerate roots") },
        );
        assert!(matches!(
            guarded,
            Err(ProcessRegionOwnedTermTermBuildPreparationFailure::EncodeFenced)
        ));
    });
    assert_eq!(owned.as_ref().unwrap().as_ptr(), original_source);
    assert!(plan.is_some());
    assert_eq!(heap.observation(), before);
    heap.with_term_scope(|mut scope| scope.release_encode_fence(&lease, serial, &claim).unwrap());
    heap.with_term_scope(|mut scope| {
        let nil = scope.nil();
        // The fresh owner has no young allocation yet. Once the claim lifts,
        // these become ordinary capacity misses rather than writer refusals.
        assert_eq!(
            scope.with_young_cursor(|c| c.alloc_cons(nil, nil)),
            Ok(None)
        );
        assert_eq!(
            scope.with_young_cursor(|c| c.alloc_tuple_from_slice(&[nil])),
            Ok(None)
        );
    });
}
