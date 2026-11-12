//! Fragment heap-copy tests.

use super::*;

#[test]
pub(super) fn fragment_heap_copy_installs_inline_binary_families_without_a_cold_owner() {
    for (kind, bit_len, data) in [
        (ObjectKind::Binary, 0, vec![]),
        (ObjectKind::Binary, 8, vec![0xa5_u64 << 56]),
        (ObjectKind::Binary, 512, vec![0x0123_4567_89ab_cdef; 8]),
        (ObjectKind::BitBinary, 1, vec![1_u64 << 63]),
        (ObjectKind::BitBinary, 511, {
            let mut data = vec![u64::MAX; 8];
            data[7] &= u64::MAX << 1;
            data
        }),
    ] {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        assert_eq!(owner.requested_bytes().unwrap(), size_of::<RegionSetCore>());
        let source = LiveB5Source::open(&owner).unwrap();
        assert_eq!(source.core.cold.capacity(), 0);
        assert_eq!(source.core.cold.len(), 0);
        let fragment = fragments.sealed_inline_binary(kind, bit_len, &data);
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let success = owner
            .install_fragment_copy(&domain.lease, Box::new([]), transit)
            .unwrap_or_else(|_| panic!("inline Fragment binary copy must succeed"));
        assert_eq!(success.exported_roots.len(), 1);
        assert_eq!(
            success.imported_allocation_words,
            2 + usize::try_from(bit_len.div_ceil(64)).unwrap()
        );
        let root = success.exported_roots[0];
        assert!(matches!(
            root.decode().unwrap(),
            DecodedExecutionWord::Direct(DirectReference {
                kind: DirectKind::Boxed,
                ..
            })
        ));
        let projection = owner_projection_state(&success.owner);
        assert_fragment_reserved_geometry(&success.owner, 64);
        assert_eq!(projection.descriptor.young_len, 3 + data.len());
        assert_eq!(projection.descriptor.cold_len, 0);
        assert_eq!(projection.direct_words[0].2, DirectStartShape::Boxed);
        assert_eq!(
            projection.direct_words[0].3,
            ObjectStorageWord::header(kind, (2 + data.len()) as u64).unwrap()
        );
        assert_eq!(
            projection.direct_words[1].3,
            ObjectStorageWord::from_raw(BINARY_WINDOW_INLINE)
        );
        assert_eq!(
            projection.direct_words[2].3,
            ObjectStorageWord::from_raw(bit_len)
        );
        for (index, raw) in data.iter().copied().enumerate() {
            assert_eq!(
                projection.direct_words[index + 3].3,
                ObjectStorageWord::from_raw(raw)
            );
        }
        assert_eq!(
            success.owner.scan_binary_vheap(&[root]).unwrap(),
            B5BinaryVHeapScan::default()
        );
        success.owner.close();
    }
}

#[test]
pub(super) fn fragment_heap_copy_installs_one_fresh_lease_for_aliased_binary_locus() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let bytes: Arc<[u8]> = Arc::from(vec![0xa5; 65]);
    let fragment = fragments.sealed_leased_binary(
        BinaryStorage::ordinary(Arc::clone(&bytes)),
        ObjectKind::Binary,
        520,
        0,
        2,
    );
    let transit = owner
        .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
        .unwrap();
    let success = owner
        .install_fragment_copy(&domain.lease, Box::new([]), transit)
        .unwrap_or_else(|_| panic!("leased Fragment binary copy must succeed"));
    assert_eq!(success.imported_allocation_words, 8);
    assert_eq!(success.exported_roots.len(), 2);
    assert_eq!(success.exported_roots[0], success.exported_roots[1]);
    let projection = owner_projection_state(&success.owner);
    assert_fragment_reserved_geometry(&success.owner, 64);
    assert_eq!(projection.descriptor.young_len, 6);
    assert_eq!(projection.descriptor.cold_len, 1);
    assert_eq!(projection.direct_words[0].2, DirectStartShape::Boxed);
    assert_eq!(
        projection.direct_words[0].3,
        ObjectStorageWord::header(ObjectKind::Binary, 5).unwrap()
    );
    assert_eq!(
        projection.direct_words[1].3,
        ObjectStorageWord::from_raw(BINARY_WINDOW_LEASED)
    );
    assert_eq!(
        projection.direct_words[2].3,
        ObjectStorageWord::from_raw(520)
    );
    assert_eq!(projection.direct_words[3].3, ObjectStorageWord::from_raw(0));
    assert_eq!(
        projection.direct_words[4].3,
        ObjectStorageWord::execution(external_word(1))
    );
    assert_eq!(
        projection.direct_words[5].3,
        ObjectStorageWord::from_raw(DescriptorSlotGeneration::INITIAL.get())
    );
    let DescriptorProjectionState::BinaryLease {
        reference,
        retained_bytes,
        generation,
        ..
    } = projection.descriptors[0]
    else {
        panic!("imported support slot must own a binary lease")
    };
    assert_eq!(reference.one_based_slot, NonZeroU32::MIN);
    assert_eq!(reference.generation, DescriptorSlotGeneration::INITIAL);
    assert_eq!(retained_bytes, 65);
    assert_eq!(generation, BinaryLeaseGeneration::Young);
    assert_eq!(
        success
            .owner
            .scan_binary_vheap(&[success.exported_roots[0]])
            .unwrap(),
        B5BinaryVHeapScan {
            young_words: 8,
            young_leases: 1,
            ..Default::default()
        }
    );
    assert_eq!(
        fragments.fragment_domain.lifecycle_snapshot().retirements,
        1
    );
    drop(bytes);
    success.owner.close();
}

#[test]
pub(super) fn fragment_heap_copy_resource_aliases_share_one_fresh_cold_slot() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let (resource_ref, close_calls, drops) = resource_fixture(None);
    let alias = resource_ref.clone();
    let identity = alias.as_ptr().addr();
    let manifest_before = fragments.manifest_domain.conservation();
    let fragment = fragments.sealed_resource(resource_ref, 2);
    assert_eq!(alias.strong_count(), 2);
    let transit = owner
        .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
        .unwrap();
    let success = owner
        .install_fragment_copy(&domain.lease, Box::new([]), transit)
        .unwrap_or_else(|_| panic!("aliased Fragment Resource copy must succeed"));
    assert_eq!(success.exported_roots.as_ref(), [external_word(1); 2]);
    assert_eq!(alias.strong_count(), 2);
    let projection = owner_projection_state(&success.owner);
    assert_eq!(
        projection.requested_bytes,
        super::b5_families::physical_requested_bytes(&success.owner)
    );
    assert_eq!(projection.descriptor.young_len, 0);
    assert_eq!(projection.descriptor.cold_len, 1);
    assert!(projection.direct_words.is_empty());
    let DescriptorProjectionState::Resource {
        reference,
        identity: observed_identity,
        closed,
    } = projection.descriptors[0]
    else {
        panic!("the imported locus must own a Resource descriptor")
    };
    assert_eq!(reference.one_based_slot, NonZeroU32::MIN);
    assert_eq!(reference.generation, DescriptorSlotGeneration::INITIAL);
    assert_eq!(reference.kind, DescriptorRecordKind::ResidentResource);
    assert_eq!(observed_identity, identity);
    assert!(!closed);
    match success.owner.project_descriptor(reference).unwrap() {
        ResidentDescriptorView::Resource(descriptor) => {
            assert!(descriptor.resource.ptr_eq(&alias));
            assert_eq!(descriptor.resource.type_name(), alias.type_name());
        }
        _ => panic!("the fresh slot must project the Resource owner"),
    }
    let manifest_after = fragments.manifest_domain.conservation();
    assert_eq!(
        manifest_after.acquired.resource,
        manifest_before.acquired.resource + 1
    );
    assert_eq!(
        manifest_after.released.resource,
        manifest_before.released.resource + 1
    );
    assert_eq!(close_calls.load(Ordering::SeqCst), 0);
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    success.owner.close();
    assert_eq!(alias.strong_count(), 1);
    assert_eq!(close_calls.load(Ordering::SeqCst), 0);
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    drop(alias);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

#[test]
pub(super) fn fragment_heap_copy_distinct_resource_loci_keep_distinct_slots_and_state() {
    for initially_closed in [false, true] {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let (resource_ref, close_calls, drops) = resource_fixture(None);
        let alias = resource_ref.clone();
        if initially_closed {
            alias.close();
        }
        let identity = alias.as_ptr().addr();
        let fragment = fragments.sealed_two_resources(resource_ref);
        assert_eq!(alias.strong_count(), 3);
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let success = owner
            .install_fragment_copy(&domain.lease, Box::new([]), transit)
            .unwrap_or_else(|_| panic!("distinct Fragment Resource loci must copy"));
        assert_eq!(
            success.exported_roots.as_ref(),
            [external_word(1), external_word(2)]
        );
        assert_eq!(alias.strong_count(), 3);
        let projection = owner_projection_state(&success.owner);
        assert_eq!(
            projection.requested_bytes,
            super::b5_families::physical_requested_bytes(&success.owner)
        );
        assert_eq!(projection.descriptor.young_len, 0);
        assert_eq!(projection.descriptor.cold_len, 2);
        assert!(projection.direct_words.is_empty());
        for (index, descriptor) in projection.descriptors.iter().enumerate() {
            let DescriptorProjectionState::Resource {
                reference,
                identity: observed_identity,
                closed,
            } = descriptor
            else {
                panic!("each distinct locus must own a Resource descriptor")
            };
            assert_eq!(reference.one_based_slot.get() as usize, index + 1);
            assert_eq!(reference.generation, DescriptorSlotGeneration::INITIAL);
            assert_eq!(reference.kind, DescriptorRecordKind::ResidentResource);
            assert_eq!(*observed_identity, identity);
            assert_eq!(*closed, initially_closed);
        }
        assert_eq!(
            close_calls.load(Ordering::SeqCst),
            usize::from(initially_closed)
        );
        success.owner.close();
        assert_eq!(alias.strong_count(), 1);
        assert_eq!(
            close_calls.load(Ordering::SeqCst),
            usize::from(initially_closed)
        );
        drop(alias);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }
}

#[test]
pub(super) fn fragment_heap_copy_mixed_binary_resource_order_is_manifest_independent() {
    for resource_entry_first in [false, true] {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let bytes: Arc<[u8]> = Arc::from(vec![0x5c; 65]);
        let (resource_ref, close_calls, drops) = resource_fixture(None);
        let alias = resource_ref.clone();
        let identity = alias.as_ptr().addr();
        let fragment = fragments.sealed_mixed_binary_resource(
            BinaryStorage::ordinary(Arc::clone(&bytes)),
            resource_ref,
            resource_entry_first,
        );
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let success = owner
            .install_fragment_copy(&domain.lease, Box::new([]), transit)
            .unwrap_or_else(|_| panic!("mixed Fragment owners must copy"));
        assert_eq!(success.exported_roots.len(), 2);
        assert!(matches!(
            success.exported_roots[0].decode().unwrap(),
            DecodedExecutionWord::Direct(DirectReference {
                kind: DirectKind::Boxed,
                ..
            })
        ));
        assert_eq!(success.exported_roots[1], external_word(2));
        let projection = owner_projection_state(&success.owner);
        assert_fragment_reserved_geometry(&success.owner, 64);
        assert_eq!(projection.descriptor.young_len, 6);
        assert_eq!(projection.descriptor.cold_len, 2);
        assert!(matches!(
            projection.descriptors[0],
            DescriptorProjectionState::BinaryLease { .. }
        ));
        let DescriptorProjectionState::Resource {
            reference,
            identity: observed_identity,
            closed,
        } = projection.descriptors[1]
        else {
            panic!("the Resource root must select the second cold slot")
        };
        assert_eq!(reference.one_based_slot.get(), 2);
        assert_eq!(reference.generation, DescriptorSlotGeneration::INITIAL);
        assert_eq!(observed_identity, identity);
        assert!(!closed);
        assert_eq!(Arc::strong_count(&bytes), 2);
        assert_eq!(alias.strong_count(), 2);
        success.owner.close();
        assert_eq!(Arc::strong_count(&bytes), 1);
        assert_eq!(alias.strong_count(), 1);
        assert_eq!(close_calls.load(Ordering::SeqCst), 0);
        drop(alias);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }
}

#[test]
pub(super) fn fragment_heap_copy_resource_import_has_exact_inhabited_layout_delta() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    for (resource_count, expected_cold_len) in [(1, 2), (2, 3)] {
        let owner = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young: direct_input_with_capacity(3, 7, DirectStartShape::Boxed),
                old: direct_input_with_capacity(2, 10, DirectStartShape::Cons),
                resident_descriptors: vec![Some(float(1.25))].into_boxed_slice(),
                descriptor_capacity: 4,
            },
        )
        .unwrap();
        let before = owner_projection_state(&owner);
        assert_eq!(
            before.requested_bytes,
            super::b5_families::physical_requested_bytes(&owner)
        );
        let existing_roots = vec![
            owner
                .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
                .unwrap(),
            external_word(1),
        ]
        .into_boxed_slice();
        let (resource_ref, close_calls, drops) = resource_fixture(None);
        let alias = resource_ref.clone();
        let fragment = if resource_count == 1 {
            fragments.sealed_resource(resource_ref, 1)
        } else {
            fragments.sealed_two_resources(resource_ref)
        };
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let success = owner
            .install_fragment_copy(&domain.lease, existing_roots, transit)
            .unwrap_or_else(|_| panic!("the inhabited Resource import must install"));
        let after = owner_projection_state(&success.owner);
        assert_fragment_reserved_geometry(&success.owner, 7);
        assert_eq!(after.requested_bytes, before.requested_bytes);
        assert_eq!(
            after.requested_bytes,
            super::b5_families::physical_requested_bytes(&success.owner)
        );
        assert_eq!(after.descriptor.young_len, 3);
        assert_eq!(after.descriptor.young_capacity, 7);
        assert_eq!(after.descriptor.cold_len, expected_cold_len);
        assert_eq!(after.descriptor.cold_capacity, 4);
        assert_eq!(success.existing_roots.len(), 2);
        assert_eq!(success.exported_roots.len(), resource_count);
        assert_eq!(alias.strong_count(), resource_count + 1);
        success.owner.close();
        assert_eq!(alias.strong_count(), 1);
        assert_eq!(close_calls.load(Ordering::SeqCst), 0);
        drop(alias);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }
}

#[test]
pub(super) fn fragment_heap_copy_magic_aliases_and_distinct_loci_have_exact_cold_geometry() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);

    let identity = Ref::external(
        erly_symbols::Ref::new(
            Atom::known("fragment-magic@copy.test"),
            7,
            &[113, (1 << 16) | (1 << 17), 0, 0x43, 0],
        )
        .unwrap(),
    );
    let expected = identity.clone();
    let (payload, saves, drops) = tracked_magic_payload(None);
    let payload_alias = payload.clone();
    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let fragment = fragments.sealed_magic(identity, payload, 2);
    let transit = owner
        .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
        .unwrap();
    let success = owner
        .install_fragment_copy(&domain.lease, Box::new([]), transit)
        .unwrap_or_else(|_| panic!("aliased MagicRef roots must install once per locus"));
    let projection = owner_projection_state(&success.owner);
    assert_eq!(
        projection.requested_bytes,
        super::b5_families::physical_requested_bytes(&success.owner)
    );
    assert_eq!(projection.descriptor.young_len, 0);
    assert_eq!(projection.descriptor.cold_len, 1);
    assert_eq!(
        success.exported_roots.as_ref(),
        [external_word(1), external_word(1)]
    );
    let reference = success
        .owner
        .descriptor_reference(NonZeroU32::new(1).unwrap())
        .unwrap();
    assert_eq!(reference.kind, DescriptorRecordKind::ResidentMagicRef);
    assert_eq!(reference.generation, DescriptorSlotGeneration::INITIAL);
    match success.owner.project_descriptor(reference).unwrap() {
        ResidentDescriptorView::MagicRef(descriptor) => {
            assert_eq!(descriptor.identity, expected);
            assert!(!descriptor.identity.is_internal());
            assert!(descriptor.payload.same_shell(&payload_alias));
        }
        _ => panic!("the MagicRef root must select the 0x84 descriptor"),
    }
    assert_eq!(saves.load(Ordering::SeqCst), 0);
    success.owner.close();
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    drop(payload_alias);
    assert_eq!(drops.load(Ordering::SeqCst), 1);

    let identity = domain.vm.mint_ref_words(&[127, 0, 5, 0]).unwrap();
    let expected = identity.clone();
    let (payload, saves, drops) = tracked_magic_payload(None);
    let payload_alias = payload.clone();
    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let fragment = fragments.sealed_two_magic(identity, payload);
    let transit = owner
        .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
        .unwrap();
    let success = owner
        .install_fragment_copy(&domain.lease, Box::new([]), transit)
        .unwrap_or_else(|_| panic!("distinct equal-shell MagicRef loci must stay distinct"));
    let projection = owner_projection_state(&success.owner);
    assert_eq!(
        projection.requested_bytes,
        super::b5_families::physical_requested_bytes(&success.owner)
    );
    assert_eq!(projection.descriptor.young_len, 0);
    assert_eq!(projection.descriptor.cold_len, 2);
    assert_eq!(
        success.exported_roots.as_ref(),
        [external_word(1), external_word(2)]
    );
    for one_based in 1..=2 {
        let reference = success
            .owner
            .descriptor_reference(NonZeroU32::new(one_based).unwrap())
            .unwrap();
        assert_eq!(reference.kind, DescriptorRecordKind::ResidentMagicRef);
        assert_eq!(reference.generation, DescriptorSlotGeneration::INITIAL);
        match success.owner.project_descriptor(reference).unwrap() {
            ResidentDescriptorView::MagicRef(descriptor) => {
                assert_eq!(descriptor.identity, expected);
                assert!(descriptor.identity.is_internal());
                assert!(descriptor.payload.same_shell(&payload_alias));
            }
            _ => panic!("each MagicRef locus must retain one exact shell"),
        }
    }
    assert_eq!(saves.load(Ordering::SeqCst), 0);
    success.owner.close();
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    drop(payload_alias);
    assert_eq!(drops.load(Ordering::SeqCst), 1);

    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: direct_input_with_capacity(3, 7, DirectStartShape::Boxed),
            old: direct_input_with_capacity(2, 10, DirectStartShape::Cons),
            resident_descriptors: vec![Some(float(1.25))].into_boxed_slice(),
            descriptor_capacity: 4,
        },
    )
    .unwrap();
    let before = owner_projection_state(&owner);
    assert_eq!(
        before.requested_bytes,
        super::b5_families::physical_requested_bytes(&owner)
    );
    let (payload, saves, drops) = tracked_magic_payload(None);
    let payload_alias = payload.clone();
    let fragment = fragments.sealed_magic(domain.vm.mint_ref_words(&[129]).unwrap(), payload, 1);
    let transit = owner
        .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
        .unwrap();
    let success = owner
        .install_fragment_copy(&domain.lease, Box::new([]), transit)
        .unwrap_or_else(|_| panic!("one inhabited MagicRef import must install"));
    let after = owner_projection_state(&success.owner);
    assert_fragment_reserved_geometry(&success.owner, 7);
    assert_eq!(
        after.requested_bytes,
        before.requested_bytes + size_of::<ContainedMagicRefDescriptor>()
    );
    assert_eq!(
        after.requested_bytes,
        super::b5_families::physical_requested_bytes(&success.owner)
    );
    assert_eq!(after.descriptor.cold_len, 2);
    assert_eq!(after.descriptor.cold_capacity, 4);
    assert_eq!(saves.load(Ordering::SeqCst), 0);
    success.owner.close();
    drop(payload_alias);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

#[test]
pub(super) fn fragment_heap_copy_resource_magic_order_preserves_exact_descriptor_density() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    for magic_entry_first in [false, true] {
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let (resource, close_calls, resource_drops) = resource_fixture(None);
        let resource_alias = resource.clone();
        let identity = domain
            .vm
            .mint_magic_ref(crate::magic_ref_counter_words(131))
            .unwrap();
        let expected = identity.clone();
        let (payload, saves, magic_drops) = tracked_magic_payload(None);
        let payload_alias = payload.clone();
        let fragment =
            fragments.sealed_resource_magic(resource, identity, payload, magic_entry_first);
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let success = owner
            .install_fragment_copy(&domain.lease, Box::new([]), transit)
            .unwrap_or_else(|_| panic!("Resource and MagicRef must install in locus order"));
        let projection = owner_projection_state(&success.owner);
        assert_eq!(
            projection.requested_bytes,
            super::b5_families::physical_requested_bytes(&success.owner)
        );
        assert_eq!(projection.descriptor.young_len, 0);
        assert_eq!(projection.descriptor.cold_len, 2);
        assert_eq!(
            success.exported_roots.as_ref(),
            [external_word(1), external_word(2)]
        );
        let resource_index = usize::from(magic_entry_first);
        let magic_index = usize::from(!magic_entry_first);
        let DescriptorProjectionState::Resource {
            reference: resource_reference,
            identity: resource_identity,
            closed,
        } = projection.descriptors[resource_index]
        else {
            panic!("the Resource structural locus must remain a Resource descriptor")
        };
        assert_eq!(
            resource_reference.kind,
            DescriptorRecordKind::ResidentResource
        );
        assert_eq!(
            resource_reference.generation,
            DescriptorSlotGeneration::INITIAL
        );
        assert_eq!(resource_identity, resource_alias.as_ptr().addr());
        assert!(!closed);
        let magic_reference = success
            .owner
            .descriptor_reference(NonZeroU32::new((magic_index + 1) as u32).unwrap())
            .unwrap();
        assert_eq!(magic_reference.kind, DescriptorRecordKind::ResidentMagicRef);
        assert_eq!(
            magic_reference.generation,
            DescriptorSlotGeneration::INITIAL
        );
        match success.owner.project_descriptor(magic_reference).unwrap() {
            ResidentDescriptorView::MagicRef(descriptor) => {
                assert_eq!(descriptor.identity, expected);
                assert!(descriptor.payload.same_shell(&payload_alias));
            }
            _ => panic!("the MagicRef structural locus must remain a MagicRef descriptor"),
        }
        assert_eq!(saves.load(Ordering::SeqCst), 0);
        success.owner.close();
        assert_eq!(close_calls.load(Ordering::SeqCst), 0);
        assert_eq!(resource_drops.load(Ordering::SeqCst), 0);
        assert_eq!(magic_drops.load(Ordering::SeqCst), 0);
        drop(resource_alias);
        drop(payload_alias);
        assert_eq!(resource_drops.load(Ordering::SeqCst), 1);
        assert_eq!(magic_drops.load(Ordering::SeqCst), 1);
    }
}

#[test]
pub(super) fn fragment_heap_copy_magic_faults_preserve_inhabited_owner_roots_and_shell() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    for fault in [
        FragmentHeapCopyFaultPoint::BeforePlanning,
        FragmentHeapCopyFaultPoint::AfterMagicPrepared,
        FragmentHeapCopyFaultPoint::AfterPlanning,
        FragmentHeapCopyFaultPoint::AfterImportedRecord(1),
        FragmentHeapCopyFaultPoint::AfterImportedSlot(1),
        FragmentHeapCopyFaultPoint::AfterExportedRoot(1),
        FragmentHeapCopyFaultPoint::AfterCandidateValidation,
        FragmentHeapCopyFaultPoint::BeforeFinalMatch,
        FragmentHeapCopyFaultPoint::BeforeSwap,
    ] {
        let owner = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young: direct_input_with_capacity(3, 7, DirectStartShape::Boxed),
                old: direct_input_with_capacity(2, 5, DirectStartShape::Cons),
                resident_descriptors: vec![Some(float(1.25))].into_boxed_slice(),
                descriptor_capacity: 4,
            },
        )
        .unwrap();
        let projection = owner_projection_state(&owner);
        let roots = vec![
            owner
                .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
                .unwrap(),
            external_word(1),
        ]
        .into_boxed_slice();
        let roots_content = roots.clone();
        let roots_ptr = roots.as_ptr();
        let identity = domain.vm.mint_ref_words(&[137, 0, 0x43]).unwrap();
        let (payload, saves, drops) = tracked_magic_payload(None);
        let payload_alias = payload.clone();
        let manifest_before = fragments.manifest_domain.conservation();
        let fragment = fragments.sealed_magic(identity, payload, 1);
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let physical_before = test_lifecycle();
        let failure = owner
            .install_fragment_copy_with_fault(&domain.lease, roots, transit, fault)
            .err()
            .expect("each MagicRef copy boundary must reject before replacement");
        assert_eq!(
            failure.rejection,
            FragmentHeapCopyRejection::Injected(fault)
        );
        assert_eq!(owner_projection_state(&failure.owner), projection);
        assert_eq!(failure.existing_roots.as_ptr(), roots_ptr);
        assert_eq!(failure.existing_roots, roots_content);
        assert_eq!(saves.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        let manifest_after = fragments.manifest_domain.conservation();
        assert_eq!(
            manifest_after.acquired.magic,
            manifest_before.acquired.magic + 1
        );
        assert_eq!(
            manifest_after.released.magic,
            manifest_before.released.magic + 1
        );
        let physical_after = test_lifecycle();
        assert_eq!(
            physical_after.fragment_copy_commits,
            physical_before.fragment_copy_commits
        );
        let candidate = usize::from(!matches!(
            fault,
            FragmentHeapCopyFaultPoint::BeforePlanning
                | FragmentHeapCopyFaultPoint::AfterMagicPrepared
                | FragmentHeapCopyFaultPoint::AfterPlanning
        ));
        assert_eq!(
            physical_after.allocations - physical_before.allocations,
            candidate
        );
        assert_eq!(
            physical_after.deallocations - physical_before.deallocations,
            candidate
        );
        failure.owner.close();
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        drop(payload_alias);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }
}

#[test]
pub(super) fn fragment_heap_copy_magic_existing_relocation_and_two_slot_faults_are_atomic() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    for point in [
        RelocationFaultPoint::BeforeAllocation,
        RelocationFaultPoint::AfterHeader,
        RelocationFaultPoint::AfterDescriptor,
        RelocationFaultPoint::AfterDescriptorPayloadClone(1),
        RelocationFaultPoint::AfterDescriptorRecord(1),
        RelocationFaultPoint::AfterDescriptorSlot(1),
    ] {
        let fault = FragmentHeapCopyFaultPoint::Existing(point);
        let owner = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young: direct_input_with_capacity(3, 7, DirectStartShape::Boxed),
                old: direct_input_with_capacity(2, 5, DirectStartShape::Cons),
                resident_descriptors: vec![Some(float(1.25))].into_boxed_slice(),
                descriptor_capacity: 4,
            },
        )
        .unwrap();
        let projection = owner_projection_state(&owner);
        let roots = vec![external_word(1)].into_boxed_slice();
        let identity = domain.vm.mint_ref_words(&[149]).unwrap();
        let (payload, saves, drops) = tracked_magic_payload(None);
        let payload_alias = payload.clone();
        let fragment = fragments.sealed_magic(identity, payload, 1);
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let failure = owner
            .install_fragment_copy_with_fault(&domain.lease, roots, transit, fault)
            .err()
            .unwrap_or_else(|| panic!("existing-owner relocation fault {point:?} must reject"));
        assert_eq!(
            failure.rejection,
            FragmentHeapCopyRejection::Injected(fault)
        );
        assert_eq!(owner_projection_state(&failure.owner), projection);
        assert_eq!(saves.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        failure.owner.close();
        drop(payload_alias);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    for fault in (1..=2).flat_map(|ordinal| {
        [
            FragmentHeapCopyFaultPoint::AfterImportedRecord(ordinal),
            FragmentHeapCopyFaultPoint::AfterImportedSlot(ordinal),
        ]
    }) {
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let identity = domain.vm.mint_ref_words(&[151]).unwrap();
        let (payload, saves, drops) = tracked_magic_payload(None);
        let payload_alias = payload.clone();
        let fragment = fragments.sealed_two_magic(identity, payload);
        let physical_before = test_lifecycle();
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let failure = owner
            .install_fragment_copy_with_fault(&domain.lease, Box::new([]), transit, fault)
            .err()
            .expect("each MagicRef record and slot boundary must reject atomically");
        assert_eq!(
            failure.rejection,
            FragmentHeapCopyRejection::Injected(fault)
        );
        assert_eq!(saves.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        let physical_after = test_lifecycle();
        let ordinal = match fault {
            FragmentHeapCopyFaultPoint::AfterImportedRecord(ordinal)
            | FragmentHeapCopyFaultPoint::AfterImportedSlot(ordinal) => ordinal,
            _ => unreachable!("the two-MagicRef fault cohort is closed"),
        };
        assert_eq!(
            physical_after.initialized_records_dropped
                - physical_before.initialized_records_dropped,
            ordinal
        );
        failure.owner.close();
        drop(payload_alias);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }
}

#[test]
pub(super) fn fragment_heap_copy_magic_moves_across_receiver_growth_and_collection_without_save() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let identity = Ref::external(
        erly_symbols::Ref::new(
            Atom::known("fragment-magic@movement.test"),
            11,
            &[157, 1 << 17, 0, 0x43, 0],
        )
        .unwrap(),
    );
    let expected = identity.clone();
    let (payload, saves, drops) = tracked_magic_payload(None);
    let payload_alias = payload.clone();
    let fragment = fragments.sealed_magic(identity, payload, 2);
    let transit = owner
        .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
        .unwrap();
    let transit = std::thread::scope(|scope| scope.spawn(move || transit).join().unwrap());
    let success = owner
        .install_fragment_copy(&domain.lease, Box::new([]), transit)
        .unwrap_or_else(|_| panic!("a moved MagicRef source must install"));
    let grown = success
        .owner
        .grow_stopped(
            success.exported_roots,
            B5Growth {
                young_capacity: 2,
                old_capacity: 1,
                cold_capacity: 3,
            },
        )
        .ok()
        .expect("the imported MagicRef must survive stopped growth");
    let collected = grown
        .owner
        .collect_stopped(grown.roots)
        .ok()
        .expect("the imported MagicRef must survive stopped collection");
    assert_eq!(
        collected.roots.as_ref(),
        [external_word(1), external_word(1)]
    );
    let reference = collected
        .owner
        .descriptor_reference(NonZeroU32::MIN)
        .unwrap();
    assert_eq!(reference.kind, DescriptorRecordKind::ResidentMagicRef);
    assert_eq!(reference.generation, DescriptorSlotGeneration::INITIAL);
    match collected.owner.project_descriptor(reference).unwrap() {
        ResidentDescriptorView::MagicRef(descriptor) => {
            assert_eq!(descriptor.identity, expected);
            assert!(!descriptor.identity.is_internal());
            assert!(descriptor.payload.same_shell(&payload_alias));
        }
        _ => panic!("movement must preserve the exact MagicRef shell"),
    }
    assert_eq!(saves.load(Ordering::SeqCst), 0);
    collected.owner.close();
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    drop(payload_alias);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

#[test]
fn fragment_heap_copy_hostile_magic_prepared_record_and_final_drop_are_contained() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    for fault in [
        FragmentHeapCopyFaultPoint::AfterMagicPrepared,
        FragmentHeapCopyFaultPoint::AfterImportedRecord(1),
    ] {
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let panic_payload_drops = Arc::new(AtomicUsize::new(0));
        let (payload, saves, drops) = tracked_magic_payload(Some(Arc::clone(&panic_payload_drops)));
        let manifest_before = fragments.manifest_domain.conservation();
        let fragment =
            fragments.sealed_magic(domain.vm.mint_ref_words(&[163]).unwrap(), payload, 1);
        let physical_before = test_lifecycle();
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let failure = owner
            .install_fragment_copy_with_fault(&domain.lease, Box::new([]), transit, fault)
            .err()
            .expect("a hostile MagicRef cannot replace the selected copy rejection");
        assert_eq!(
            failure.rejection,
            FragmentHeapCopyRejection::Injected(fault)
        );
        assert_eq!(failure.retirement_incident, None);
        assert_eq!(saves.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert_eq!(panic_payload_drops.load(Ordering::SeqCst), 0);
        let manifest_after = fragments.manifest_domain.conservation();
        assert_eq!(
            manifest_after.acquired.magic,
            manifest_before.acquired.magic + 1
        );
        assert_eq!(
            manifest_after.released.magic,
            manifest_before.released.magic + 1
        );
        let physical_after = test_lifecycle();
        let candidate = usize::from(fault != FragmentHeapCopyFaultPoint::AfterMagicPrepared);
        assert_eq!(
            physical_after.allocations - physical_before.allocations,
            candidate
        );
        assert_eq!(
            physical_after.deallocations - physical_before.deallocations,
            candidate
        );
        failure.owner.close();
    }

    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let panic_payload_drops = Arc::new(AtomicUsize::new(0));
    let (payload, saves, drops) = tracked_magic_payload(Some(Arc::clone(&panic_payload_drops)));
    let fragment = fragments.sealed_magic(domain.vm.mint_ref_words(&[167]).unwrap(), payload, 1);
    let transit = owner
        .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
        .unwrap();
    let success = owner
        .install_fragment_copy(&domain.lease, Box::new([]), transit)
        .unwrap_or_else(|_| panic!("the hostile MagicRef owner must install"));
    assert_eq!(saves.load(Ordering::SeqCst), 0);
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    let before = test_lifecycle();
    success.owner.close();
    let after = test_lifecycle();
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    assert_eq!(panic_payload_drops.load(Ordering::SeqCst), 0);
    assert_eq!(after.deallocations, before.deallocations + 1);
    assert_eq!(
        after.close_terminalizations,
        before.close_terminalizations + 1
    );
}

#[test]
fn fragment_heap_copy_hostile_magic_second_record_panic_and_later_retirement_continue() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let (resource, close_calls, resource_drops) = resource_fixture(None);
    let panic_payload_drops = Arc::new(AtomicUsize::new(0));
    let (payload, saves, magic_drops) =
        tracked_magic_payload(Some(Arc::clone(&panic_payload_drops)));
    let fragment = fragments.sealed_resource_magic(
        resource,
        domain.vm.mint_ref_words(&[173]).unwrap(),
        payload,
        false,
    );
    let physical_before = test_lifecycle();
    let transit = owner
        .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
        .unwrap();
    let failure = owner
        .install_fragment_copy_with_fault(
            &domain.lease,
            Box::new([]),
            transit,
            FragmentHeapCopyFaultPoint::PanicAfterImportedRecord(2),
        )
        .err()
        .expect("the MagicRef second-record preparation panic must be contained");
    assert_eq!(
        failure.rejection,
        FragmentHeapCopyRejection::PreparationPanicked
    );
    assert_eq!(failure.retirement_incident, None);
    assert_eq!(saves.load(Ordering::SeqCst), 0);
    assert_eq!(magic_drops.load(Ordering::SeqCst), 1);
    assert_eq!(panic_payload_drops.load(Ordering::SeqCst), 0);
    assert_eq!(close_calls.load(Ordering::SeqCst), 0);
    assert_eq!(resource_drops.load(Ordering::SeqCst), 1);
    let physical_after = test_lifecycle();
    assert_eq!(physical_after.allocations, physical_before.allocations + 1);
    assert_eq!(
        physical_after.deallocations,
        physical_before.deallocations + 1
    );
    assert_eq!(
        physical_after.initialized_records_dropped,
        physical_before.initialized_records_dropped + 2
    );
    failure.owner.close();

    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let (resource, close_calls, resource_drops) = resource_fixture(None);
    let panic_payload_drops = Arc::new(AtomicUsize::new(0));
    let (payload, saves, magic_drops) =
        tracked_magic_payload(Some(Arc::clone(&panic_payload_drops)));
    let fragment = fragments.sealed_resource_magic(
        resource,
        domain.vm.mint_ref_words(&[179]).unwrap(),
        payload,
        true,
    );
    let transit = owner
        .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
        .unwrap();
    let success = owner
        .install_fragment_copy(&domain.lease, Box::new([]), transit)
        .unwrap_or_else(|_| panic!("the hostile MagicRef plus later Resource must install"));
    let projection = owner_projection_state(&success.owner);
    assert!(matches!(
        projection.descriptors[0],
        DescriptorProjectionState::MagicRef { .. }
    ));
    assert!(matches!(
        projection.descriptors[1],
        DescriptorProjectionState::Resource { .. }
    ));
    let before = test_lifecycle();
    success.owner.close();
    let after = test_lifecycle();
    assert_eq!(saves.load(Ordering::SeqCst), 0);
    assert_eq!(magic_drops.load(Ordering::SeqCst), 1);
    assert_eq!(panic_payload_drops.load(Ordering::SeqCst), 0);
    assert_eq!(close_calls.load(Ordering::SeqCst), 0);
    assert_eq!(resource_drops.load(Ordering::SeqCst), 1);
    assert_eq!(after.deallocations, before.deallocations + 1);
    assert_eq!(
        after.initialized_records_dropped,
        before.initialized_records_dropped + 2,
        "the hostile MagicRef and later Resource records both retire"
    );
    assert_eq!(
        after.close_terminalizations,
        before.close_terminalizations + 1
    );
}

#[test]
fn fragment_heap_copy_one_root_plans_many_magic_loci_iteratively() {
    const COUNT: usize = 257;

    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let identity = domain.vm.mint_ref_words(&[139]).unwrap();
    let expected = identity.clone();
    let (payload, saves, drops) = tracked_magic_payload(None);
    let payload_alias = payload.clone();
    let fragment = fragments.sealed_many_magic(identity, payload, COUNT);
    let transit = owner
        .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
        .unwrap();
    let success = owner
        .install_fragment_copy(&domain.lease, Box::new([]), transit)
        .unwrap_or_else(|_| panic!("one root with many MagicRef descendants must install"));
    assert_eq!(success.exported_roots.len(), 1);
    let projection = owner_projection_state(&success.owner);
    assert_eq!(projection.descriptor.cold_len, COUNT);
    assert_eq!(projection.descriptor.young_len, 1 + COUNT);
    for one_based in 1..=COUNT {
        let reference = success
            .owner
            .descriptor_reference(NonZeroU32::new(one_based as u32).unwrap())
            .unwrap();
        assert_eq!(reference.kind, DescriptorRecordKind::ResidentMagicRef);
        assert_eq!(reference.generation, DescriptorSlotGeneration::INITIAL);
        match success.owner.project_descriptor(reference).unwrap() {
            ResidentDescriptorView::MagicRef(descriptor) => {
                assert_eq!(descriptor.identity, expected);
                assert!(descriptor.payload.same_shell(&payload_alias));
            }
            _ => panic!("each discovered MagicRef locus must own one cold descriptor"),
        }
    }
    assert_eq!(saves.load(Ordering::SeqCst), 0);
    success.owner.close();
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    drop(payload_alias);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

#[test]
pub(super) fn fragment_heap_copy_resource_faults_preserve_inhabited_owner_and_source() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    for fault in [
        FragmentHeapCopyFaultPoint::BeforePlanning,
        FragmentHeapCopyFaultPoint::AfterPlanning,
        FragmentHeapCopyFaultPoint::AfterImportedRecord(1),
        FragmentHeapCopyFaultPoint::AfterImportedSlot(1),
        FragmentHeapCopyFaultPoint::AfterExportedRoot(1),
        FragmentHeapCopyFaultPoint::AfterCandidateValidation,
        FragmentHeapCopyFaultPoint::BeforeFinalMatch,
        FragmentHeapCopyFaultPoint::BeforeSwap,
    ] {
        let owner = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young: direct_input_with_capacity(3, 7, DirectStartShape::Boxed),
                old: direct_input_with_capacity(2, 5, DirectStartShape::Cons),
                resident_descriptors: vec![Some(float(1.25))].into_boxed_slice(),
                descriptor_capacity: 4,
            },
        )
        .unwrap();
        let projection = owner_projection_state(&owner);
        let roots = vec![
            owner
                .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
                .unwrap(),
            external_word(1),
        ]
        .into_boxed_slice();
        let roots_content = roots.clone();
        let roots_ptr = roots.as_ptr();
        let (resource_ref, close_calls, drops) = resource_fixture(None);
        let alias = resource_ref.clone();
        let manifest_before = fragments.manifest_domain.conservation();
        let fragment = fragments.sealed_resource(resource_ref, 1);
        assert_eq!(alias.strong_count(), 2);
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let retirements = fragments.fragment_domain.lifecycle_snapshot().retirements;
        let physical_before = test_lifecycle();
        let failure = owner
            .install_fragment_copy_with_fault(&domain.lease, roots, transit, fault)
            .err()
            .expect("an imported Resource fault must reject before publication");
        assert_eq!(
            failure.rejection,
            FragmentHeapCopyRejection::Injected(fault)
        );
        assert_eq!(owner_projection_state(&failure.owner), projection);
        assert_eq!(failure.existing_roots.as_ptr(), roots_ptr);
        assert_eq!(failure.existing_roots, roots_content);
        assert_eq!(alias.strong_count(), 1);
        assert_eq!(close_calls.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        assert_eq!(
            fragments.fragment_domain.lifecycle_snapshot().retirements,
            retirements + 1
        );
        let manifest_after = fragments.manifest_domain.conservation();
        assert_eq!(
            manifest_after.acquired.resource,
            manifest_before.acquired.resource + 1
        );
        assert_eq!(
            manifest_after.released.resource,
            manifest_before.released.resource + 1
        );
        let physical_after = test_lifecycle();
        assert_eq!(
            physical_after.fragment_copy_commits,
            physical_before.fragment_copy_commits
        );
        let candidate = usize::from(!matches!(
            fault,
            FragmentHeapCopyFaultPoint::BeforePlanning | FragmentHeapCopyFaultPoint::AfterPlanning
        ));
        assert_eq!(
            physical_after.allocations - physical_before.allocations,
            candidate
        );
        assert_eq!(
            physical_after.deallocations - physical_before.deallocations,
            candidate
        );
        assert_eq!(
            physical_after.initialized_records_dropped
                - physical_before.initialized_records_dropped,
            candidate * 2
        );
        failure.owner.close();
        drop(alias);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }
}

#[test]
pub(super) fn fragment_heap_copy_existing_relocation_faults_keep_resource_source_live() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    for point in [
        RelocationFaultPoint::BeforeAllocation,
        RelocationFaultPoint::AfterHeader,
        RelocationFaultPoint::AfterDescriptor,
        RelocationFaultPoint::AfterYoungWord(1),
        RelocationFaultPoint::AfterDescriptorPayloadClone(1),
        RelocationFaultPoint::AfterDescriptorRecord(1),
        RelocationFaultPoint::AfterDescriptorSlot(1),
    ] {
        let fault = FragmentHeapCopyFaultPoint::Existing(point);
        let owner = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young: direct_input_with_capacity(3, 7, DirectStartShape::Boxed),
                old: direct_input_with_capacity(2, 5, DirectStartShape::Cons),
                resident_descriptors: vec![Some(float(1.25))].into_boxed_slice(),
                descriptor_capacity: 4,
            },
        )
        .unwrap();
        let projection = owner_projection_state(&owner);
        let roots = vec![
            owner
                .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
                .unwrap(),
            external_word(1),
        ]
        .into_boxed_slice();
        let roots_content = roots.clone();
        let roots_ptr = roots.as_ptr();
        let (resource_ref, close_calls, drops) = resource_fixture(None);
        let alias = resource_ref.clone();
        let manifest_before = fragments.manifest_domain.conservation();
        let fragment = fragments.sealed_resource(resource_ref, 1);
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let physical_before = test_lifecycle();
        let failure = owner
            .install_fragment_copy_with_fault(&domain.lease, roots, transit, fault)
            .err()
            .unwrap_or_else(|| panic!("existing-owner relocation fault {point:?} must reject"));
        assert_eq!(
            failure.rejection,
            FragmentHeapCopyRejection::Injected(fault)
        );
        assert_eq!(owner_projection_state(&failure.owner), projection);
        assert_eq!(failure.existing_roots.as_ptr(), roots_ptr);
        assert_eq!(failure.existing_roots, roots_content);
        assert_eq!(alias.strong_count(), 1);
        assert_eq!(close_calls.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        let manifest_after = fragments.manifest_domain.conservation();
        assert_eq!(
            manifest_after.acquired.resource,
            manifest_before.acquired.resource + 1
        );
        assert_eq!(
            manifest_after.released.resource,
            manifest_before.released.resource + 1
        );
        let physical_after = test_lifecycle();
        assert_eq!(
            physical_after.fragment_copy_commits,
            physical_before.fragment_copy_commits
        );
        let candidate = usize::from(!matches!(point, RelocationFaultPoint::BeforeAllocation));
        assert_eq!(
            physical_after.allocations - physical_before.allocations,
            candidate
        );
        assert_eq!(
            physical_after.deallocations - physical_before.deallocations,
            candidate
        );
        failure.owner.close();
        drop(alias);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn fragment_heap_copy_resource_prepared_and_record_faults_contain_hostile_source() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    for fault in [
        FragmentHeapCopyFaultPoint::AfterResourcePrepared,
        FragmentHeapCopyFaultPoint::AfterImportedRecord(1),
    ] {
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let payload_drops = Arc::new(AtomicUsize::new(0));
        let (resource_ref, close_calls, drops) = resource_fixture(Some(Arc::clone(&payload_drops)));
        let manifest_before = fragments.manifest_domain.conservation();
        let fragment = fragments.sealed_resource(resource_ref, 1);
        let physical_before = test_lifecycle();
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let failure = owner
            .install_fragment_copy_with_fault(&domain.lease, Box::new([]), transit, fault)
            .err()
            .expect("a hostile Resource cannot replace the selected copy rejection");
        assert_eq!(
            failure.rejection,
            FragmentHeapCopyRejection::Injected(fault)
        );
        assert_eq!(failure.retirement_incident, None);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert_eq!(payload_drops.load(Ordering::SeqCst), 0);
        assert_eq!(close_calls.load(Ordering::SeqCst), 0);
        let manifest_after = fragments.manifest_domain.conservation();
        assert_eq!(
            manifest_after.acquired.resource,
            manifest_before.acquired.resource + 1
        );
        assert_eq!(
            manifest_after.released.resource,
            manifest_before.released.resource + 1
        );
        let physical_after = test_lifecycle();
        let candidate = usize::from(fault != FragmentHeapCopyFaultPoint::AfterResourcePrepared);
        assert_eq!(
            physical_after.allocations - physical_before.allocations,
            candidate
        );
        assert_eq!(
            physical_after.deallocations - physical_before.deallocations,
            candidate
        );
        assert_eq!(
            physical_after.draft_descriptor_retirement_incidents
                - physical_before.draft_descriptor_retirement_incidents,
            0
        );
        assert_eq!(
            physical_after.contained_resource_retirement_incidents
                - physical_before.contained_resource_retirement_incidents,
            0
        );
        failure.owner.close();
    }
}

#[test]
pub(super) fn fragment_heap_copy_two_resource_record_slot_faults_retire_both_clones() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    for fault in (1..=2).flat_map(|ordinal| {
        [
            FragmentHeapCopyFaultPoint::AfterImportedRecord(ordinal),
            FragmentHeapCopyFaultPoint::AfterImportedSlot(ordinal),
        ]
    }) {
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let (resource_ref, close_calls, drops) = resource_fixture(None);
        let alias = resource_ref.clone();
        let manifest_before = fragments.manifest_domain.conservation();
        let fragment = fragments.sealed_two_resources(resource_ref);
        let physical_before = test_lifecycle();
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let failure = owner
            .install_fragment_copy_with_fault(&domain.lease, Box::new([]), transit, fault)
            .err()
            .expect("each Resource record and slot boundary must reject atomically");
        assert_eq!(
            failure.rejection,
            FragmentHeapCopyRejection::Injected(fault)
        );
        assert_eq!(alias.strong_count(), 1);
        assert_eq!(close_calls.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        let manifest_after = fragments.manifest_domain.conservation();
        assert_eq!(
            manifest_after.acquired.resource,
            manifest_before.acquired.resource + 2
        );
        assert_eq!(
            manifest_after.released.resource,
            manifest_before.released.resource + 2
        );
        let physical_after = test_lifecycle();
        assert_eq!(physical_after.allocations - physical_before.allocations, 1);
        assert_eq!(
            physical_after.deallocations - physical_before.deallocations,
            1
        );
        let ordinal = match fault {
            FragmentHeapCopyFaultPoint::AfterImportedRecord(ordinal)
            | FragmentHeapCopyFaultPoint::AfterImportedSlot(ordinal) => ordinal,
            _ => unreachable!("the two-Resource fault cohort is closed"),
        };
        assert_eq!(
            physical_after.initialized_records_dropped
                - physical_before.initialized_records_dropped,
            ordinal
        );
        failure.owner.close();
        drop(alias);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn fragment_heap_copy_one_root_plans_many_resource_loci_iteratively() {
    const COUNT: usize = 257;

    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let (resource_ref, close_calls, drops) = resource_fixture(None);
    let alias = resource_ref.clone();
    let identity = alias.as_ptr().addr();
    let manifest_before = fragments.manifest_domain.conservation();
    let fragment = fragments.sealed_many_resources(resource_ref, COUNT);
    assert_eq!(alias.strong_count(), COUNT + 1);
    let transit = owner
        .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
        .unwrap();
    let success = owner
        .install_fragment_copy(&domain.lease, Box::new([]), transit)
        .unwrap_or_else(|_| panic!("one root with many Resource descendants must install"));
    assert_eq!(success.exported_roots.len(), 1);
    let projection = owner_projection_state(&success.owner);
    assert_eq!(projection.descriptor.cold_len, COUNT);
    assert_eq!(projection.descriptor.young_len, 1 + COUNT);
    for (index, descriptor) in projection.descriptors.iter().enumerate() {
        let DescriptorProjectionState::Resource {
            reference,
            identity: observed_identity,
            closed,
        } = descriptor
        else {
            panic!("each discovered Resource locus must own one cold descriptor")
        };
        assert_eq!(reference.one_based_slot.get() as usize, index + 1);
        assert_eq!(reference.generation, DescriptorSlotGeneration::INITIAL);
        assert_eq!(*observed_identity, identity);
        assert!(!closed);
    }
    let manifest_after = fragments.manifest_domain.conservation();
    assert_eq!(
        manifest_after.acquired.resource,
        manifest_before.acquired.resource + COUNT as u64
    );
    assert_eq!(
        manifest_after.released.resource,
        manifest_before.released.resource + COUNT as u64
    );
    assert_eq!(alias.strong_count(), COUNT + 1);
    assert_eq!(close_calls.load(Ordering::SeqCst), 0);
    success.owner.close();
    assert_eq!(alias.strong_count(), 1);
    drop(alias);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

#[test]
pub(super) fn fragment_heap_copy_closed_resource_survives_grow_and_collect() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let (resource_ref, close_calls, drops) = resource_fixture(None);
    let alias = resource_ref.clone();
    alias.close();
    let identity = alias.as_ptr().addr();
    let fragment = fragments.sealed_resource(resource_ref, 1);
    let transit = owner
        .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
        .unwrap();
    let success = owner
        .install_fragment_copy(&domain.lease, Box::new([]), transit)
        .unwrap_or_else(|_| panic!("the closed Resource must install"));
    assert_eq!(alias.strong_count(), 2);
    let grown = success
        .owner
        .grow_stopped(
            success.exported_roots,
            B5Growth {
                young_capacity: 2,
                old_capacity: 1,
                cold_capacity: 3,
            },
        )
        .ok()
        .expect("the imported Resource must survive stopped growth");
    assert_eq!(alias.strong_count(), 2);
    let collected = grown
        .owner
        .collect_stopped(grown.roots)
        .ok()
        .expect("the imported Resource must survive stopped collection");
    assert_eq!(alias.strong_count(), 2);
    let projection = owner_projection_state(&collected.owner);
    assert_eq!(projection.descriptor.cold_len, 1);
    let DescriptorProjectionState::Resource {
        reference,
        identity: observed_identity,
        closed,
    } = projection.descriptors[0]
    else {
        panic!("the collected slot must remain a Resource descriptor")
    };
    assert_eq!(reference.one_based_slot, NonZeroU32::MIN);
    assert_eq!(reference.generation, DescriptorSlotGeneration::INITIAL);
    assert_eq!(observed_identity, identity);
    assert!(closed);
    match collected.owner.project_descriptor(reference).unwrap() {
        ResidentDescriptorView::Resource(descriptor) => {
            assert!(descriptor.resource.ptr_eq(&alias));
            assert_eq!(descriptor.resource.type_name(), alias.type_name());
        }
        _ => panic!("the relocated slot must retain the exact Resource owner"),
    }
    assert_eq!(close_calls.load(Ordering::SeqCst), 1);
    collected.owner.close();
    assert_eq!(alias.strong_count(), 1);
    assert_eq!(close_calls.load(Ordering::SeqCst), 1);
    drop(alias);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

#[test]
fn fragment_heap_copy_resource_receiver_loss_contains_final_source_drop() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let payload_drops = Arc::new(AtomicUsize::new(0));
    let (resource_ref, close_calls, drops) = resource_fixture(Some(Arc::clone(&payload_drops)));
    let manifest_before = fragments.manifest_domain.conservation();
    let fragment = fragments.sealed_resource(resource_ref, 1);
    let before = test_lifecycle();
    let transit = owner
        .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
        .unwrap();
    std::thread::scope(|scope| {
        scope
            .spawn(move || drop(transit))
            .join()
            .expect("receiver loss must contain final Resource retirement");
    });
    let manifest_after = fragments.manifest_domain.conservation();
    assert_eq!(
        manifest_after.acquired.resource,
        manifest_before.acquired.resource + 1
    );
    assert_eq!(
        manifest_after.released.resource,
        manifest_before.released.resource + 1
    );
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    assert_eq!(payload_drops.load(Ordering::SeqCst), 0);
    assert_eq!(close_calls.load(Ordering::SeqCst), 0);
    let after = test_lifecycle();
    assert_eq!(after.allocations, before.allocations);
    assert_eq!(after.deallocations, before.deallocations);
    owner.close();
}

#[test]
pub(super) fn fragment_heap_copy_resource_receiver_loss_preserves_external_alias() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let (resource_ref, close_calls, drops) = resource_fixture(None);
    let alias = resource_ref.clone();
    let manifest_before = fragments.manifest_domain.conservation();
    let fragment = fragments.sealed_resource(resource_ref, 1);
    assert_eq!(alias.strong_count(), 2);
    let transit = owner
        .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
        .unwrap();
    std::thread::scope(|scope| {
        scope.spawn(move || drop(transit)).join().unwrap();
    });
    assert_eq!(alias.strong_count(), 1);
    assert!(!alias.is_closed());
    assert_eq!(close_calls.load(Ordering::SeqCst), 0);
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    let manifest_after = fragments.manifest_domain.conservation();
    assert_eq!(
        manifest_after.acquired.resource,
        manifest_before.acquired.resource + 1
    );
    assert_eq!(
        manifest_after.released.resource,
        manifest_before.released.resource + 1
    );
    owner.close();
    drop(alias);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

#[test]
fn fragment_heap_copy_final_b5_close_contains_hostile_resource_owner() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let payload_drops = Arc::new(AtomicUsize::new(0));
    let (resource_ref, close_calls, drops) = resource_fixture(Some(Arc::clone(&payload_drops)));
    let manifest_before = fragments.manifest_domain.conservation();
    let fragment = fragments.sealed_resource(resource_ref, 1);
    let transit = owner
        .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
        .unwrap();
    let success = owner
        .install_fragment_copy(&domain.lease, Box::new([]), transit)
        .unwrap_or_else(|_| panic!("the hostile Resource owner must install"));
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    assert_eq!(payload_drops.load(Ordering::SeqCst), 0);
    assert_eq!(close_calls.load(Ordering::SeqCst), 0);
    let manifest_after = fragments.manifest_domain.conservation();
    assert_eq!(
        manifest_after.acquired.resource,
        manifest_before.acquired.resource + 1
    );
    assert_eq!(
        manifest_after.released.resource,
        manifest_before.released.resource + 1
    );
    let before = test_lifecycle();
    success.owner.close();
    let after = test_lifecycle();
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    assert_eq!(payload_drops.load(Ordering::SeqCst), 0);
    assert_eq!(close_calls.load(Ordering::SeqCst), 0);
    assert_eq!(after.allocations, before.allocations);
    assert_eq!(after.deallocations, before.deallocations + 1);
    assert_eq!(
        after.close_terminalizations,
        before.close_terminalizations + 1
    );
    assert_eq!(
        after.initialized_records_dropped, before.initialized_records_dropped,
        "the hostile Resource record is attempted but cannot report completed Drop"
    );
}

#[test]
pub(super) fn fragment_heap_copy_leased_bitbinary_and_distinct_loci_keep_exact_slots() {
    {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let fragment = fragments.sealed_leased_binary(
            BinaryStorage::ordinary(Arc::from(vec![0x5a; 65])),
            ObjectKind::BitBinary,
            513,
            7,
            1,
        );
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let success = owner
            .install_fragment_copy(&domain.lease, Box::new([]), transit)
            .unwrap_or_else(|_| panic!("unaligned leased BitBinary copy must succeed"));
        assert_eq!(success.imported_allocation_words, 8);
        let projection = owner_projection_state(&success.owner);
        assert_fragment_reserved_geometry(&success.owner, 64);
        assert_eq!(
            projection.direct_words[0].3,
            ObjectStorageWord::header(ObjectKind::BitBinary, 5).unwrap()
        );
        assert_eq!(
            projection.direct_words[2].3,
            ObjectStorageWord::from_raw(513)
        );
        assert_eq!(projection.direct_words[3].3, ObjectStorageWord::from_raw(7));
        assert_eq!(projection.descriptor.cold_len, 1);
        success.owner.close();
    }

    {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let fragment = fragments
            .sealed_two_leased_binaries(BinaryStorage::ordinary(Arc::from(vec![0x6b; 65])));
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let success = owner
            .install_fragment_copy(&domain.lease, Box::new([]), transit)
            .unwrap_or_else(|_| panic!("distinct leased loci must copy"));
        assert_eq!(success.imported_allocation_words, 16);
        let projection = owner_projection_state(&success.owner);
        assert_fragment_reserved_geometry(&success.owner, 64);
        assert_eq!(projection.descriptor.young_len, 12);
        assert_eq!(projection.descriptor.cold_len, 2);
        assert_ne!(success.exported_roots[0], success.exported_roots[1]);
        assert_eq!(
            projection.direct_words[4].3,
            ObjectStorageWord::execution(external_word(1))
        );
        assert_eq!(
            projection.direct_words[10].3,
            ObjectStorageWord::execution(external_word(2))
        );
        assert_eq!(
            success
                .owner
                .scan_binary_vheap(&success.exported_roots)
                .unwrap(),
            B5BinaryVHeapScan {
                young_words: 16,
                young_leases: 2,
                ..Default::default()
            }
        );
        let first_root = match projection.descriptors[0] {
            DescriptorProjectionState::BinaryLease { root_identity, .. } => root_identity,
            _ => panic!("first locus must own a binary lease"),
        };
        let second_root = match projection.descriptors[1] {
            DescriptorProjectionState::BinaryLease { root_identity, .. } => root_identity,
            _ => panic!("second locus must own a binary lease"),
        };
        assert_eq!(first_root, second_root);
        success.owner.close();
    }
}

#[test]
pub(super) fn fragment_heap_copy_binary_allocation_fault_is_pre_candidate_and_atomic() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: direct_input_with_capacity(3, 7, DirectStartShape::Boxed),
            old: direct_input_with_capacity(2, 5, DirectStartShape::Cons),
            resident_descriptors: vec![Some(float(1.25))].into_boxed_slice(),
            descriptor_capacity: 4,
        },
    )
    .unwrap();
    let projection = owner_projection_state(&owner);
    let roots = vec![
        owner
            .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
            .unwrap(),
        external_word(1),
    ]
    .into_boxed_slice();
    let roots_content = roots.clone();
    let roots_ptr = roots.as_ptr();
    let mut data = [u64::MAX; 8];
    data[7] <<= 1;
    let transit = owner
        .prepare_fragment_heap_copy_transit(
            &domain.lease,
            fragments.sealed_inline_binary(ObjectKind::BitBinary, 511, &data),
        )
        .unwrap();
    let physical_before = test_lifecycle();
    let retirements = fragments.fragment_domain.lifecycle_snapshot().retirements;
    let failure = match owner.install_fragment_copy_with_fault(
        &domain.lease,
        roots,
        transit,
        FragmentHeapCopyFaultPoint::BeforeBinaryInlineDataBox,
    ) {
        Ok(_) => panic!("the named inline-data exact-box seam must reject"),
        Err(failure) => failure,
    };
    assert_eq!(failure.rejection, FragmentHeapCopyRejection::Allocation);
    assert_eq!(owner_projection_state(&failure.owner), projection);
    assert_eq!(failure.existing_roots.as_ptr(), roots_ptr);
    assert_eq!(failure.existing_roots, roots_content);
    assert_eq!(
        fragments.fragment_domain.lifecycle_snapshot().retirements,
        retirements + 1
    );
    let physical_after = test_lifecycle();
    assert_eq!(physical_after.allocations, physical_before.allocations);
    assert_eq!(physical_after.deallocations, physical_before.deallocations);
    assert_eq!(
        physical_after.initialized_records_dropped,
        physical_before.initialized_records_dropped
    );
    failure.owner.close();
}

#[test]
pub(super) fn fragment_heap_copy_binary_import_has_exact_inhabited_layout_delta() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: direct_input_with_capacity(3, 7, DirectStartShape::Boxed),
            old: direct_input_with_capacity(2, 5, DirectStartShape::Cons),
            resident_descriptors: vec![Some(float(1.25))].into_boxed_slice(),
            descriptor_capacity: 4,
        },
    )
    .unwrap();
    let before = owner_projection_state(&owner);
    assert_eq!(
        before.requested_bytes,
        super::b5_families::physical_requested_bytes(&owner)
    );
    let existing_roots = vec![
        owner
            .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
            .unwrap(),
        external_word(1),
    ]
    .into_boxed_slice();
    let fragment = fragments.sealed_leased_binary(
        BinaryStorage::ordinary(Arc::from(vec![0x72; 65])),
        ObjectKind::Binary,
        520,
        0,
        1,
    );
    let transit = owner
        .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
        .unwrap();
    let success = owner
        .install_fragment_copy(&domain.lease, existing_roots, transit)
        .unwrap_or_else(|_| panic!("the inhabited binary import must install"));
    let after = owner_projection_state(&success.owner);
    assert_fragment_reserved_geometry(&success.owner, 64);
    assert_eq!(after.descriptor.young_len, 9);
    assert_eq!(after.descriptor.young_capacity, 64);
    assert_eq!(after.descriptor.cold_len, 2);
    assert_eq!(after.descriptor.cold_capacity, 4);
    assert_eq!(success.existing_roots.len(), 2);
    assert_eq!(success.exported_roots.len(), 1);
    assert_ne!(success.existing_roots[0], success.exported_roots[0]);
    success.owner.close();
}

#[test]
pub(super) fn fragment_heap_copy_binary_faults_preserve_inhabited_owner_and_source_root() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let faults = [
        FragmentHeapCopyFaultPoint::BeforePlanning,
        FragmentHeapCopyFaultPoint::AfterPlanning,
    ]
    .into_iter()
    .chain((1..=6).map(FragmentHeapCopyFaultPoint::AfterImportedWord))
    .chain([
        FragmentHeapCopyFaultPoint::AfterImportedRecord(1),
        FragmentHeapCopyFaultPoint::AfterImportedSlot(1),
    ])
    .chain((1..=3).map(FragmentHeapCopyFaultPoint::AfterImportedStartByte))
    .chain([
        FragmentHeapCopyFaultPoint::AfterExportedRoot(1),
        FragmentHeapCopyFaultPoint::AfterCandidateValidation,
        FragmentHeapCopyFaultPoint::BeforeFinalMatch,
        FragmentHeapCopyFaultPoint::BeforeSwap,
    ]);
    for fault in faults {
        let owner = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young: direct_input_with_capacity(3, 7, DirectStartShape::Boxed),
                old: direct_input_with_capacity(2, 5, DirectStartShape::Cons),
                resident_descriptors: vec![Some(float(1.25))].into_boxed_slice(),
                descriptor_capacity: 4,
            },
        )
        .unwrap();
        let projection = owner_projection_state(&owner);
        let roots = vec![
            owner
                .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
                .unwrap(),
            external_word(1),
        ]
        .into_boxed_slice();
        let roots_content = roots.clone();
        let roots_ptr = roots.as_ptr();
        let bytes: Arc<[u8]> = Arc::from(vec![0x6d; 65]);
        let manifest_before = fragments.manifest_domain.conservation();
        let fragment = fragments.sealed_leased_binary(
            BinaryStorage::ordinary(Arc::clone(&bytes)),
            ObjectKind::Binary,
            520,
            0,
            1,
        );
        assert_eq!(Arc::strong_count(&bytes), 2);
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let retirements = fragments.fragment_domain.lifecycle_snapshot().retirements;
        let physical_before = test_lifecycle();
        let failure =
            match owner.install_fragment_copy_with_fault(&domain.lease, roots, transit, fault) {
                Ok(_) => panic!("an imported binary fault must reject before publication"),
                Err(failure) => failure,
            };
        assert_eq!(
            failure.rejection,
            FragmentHeapCopyRejection::Injected(fault)
        );
        assert_eq!(owner_projection_state(&failure.owner), projection);
        assert_eq!(failure.existing_roots.as_ptr(), roots_ptr);
        assert_eq!(failure.existing_roots, roots_content);
        assert_eq!(Arc::strong_count(&bytes), 1);
        assert_eq!(
            fragments.fragment_domain.lifecycle_snapshot().retirements,
            retirements + 1
        );
        let manifest_after = fragments.manifest_domain.conservation();
        assert_eq!(
            manifest_after.acquired.binary,
            manifest_before.acquired.binary + 1
        );
        assert_eq!(
            manifest_after.released.binary,
            manifest_before.released.binary + 1
        );
        assert!(manifest_after.conserves());
        let physical_after = test_lifecycle();
        assert_eq!(
            physical_after.fragment_copy_commits,
            physical_before.fragment_copy_commits
        );
        let expected_candidate_allocations = match fault {
            FragmentHeapCopyFaultPoint::BeforePlanning
            | FragmentHeapCopyFaultPoint::AfterPlanning => 0,
            _ => 1,
        };
        assert_eq!(
            physical_after.allocations - physical_before.allocations,
            expected_candidate_allocations
        );
        assert_eq!(
            physical_after.deallocations - physical_before.deallocations,
            expected_candidate_allocations
        );
        let expected_record_drops = expected_candidate_allocations * 2;
        assert_eq!(
            physical_after.initialized_records_dropped
                - physical_before.initialized_records_dropped,
            expected_record_drops
        );
        failure.owner.close();
    }
}

#[test]
pub(super) fn fragment_heap_copy_native_source_retires_before_final_b5_owner() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let drops = Arc::new(AtomicUsize::new(0));
    let native = native_binary_lease(vec![0x71; 65], Arc::clone(&drops));
    let storage = BinaryStorage::native_resource(native.clone());
    let root_identity = storage.refc_info().id;
    let manifest_before = fragments.manifest_domain.conservation();
    let fragment = fragments.sealed_leased_binary(storage, ObjectKind::Binary, 520, 0, 1);
    let transit = owner
        .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
        .unwrap();
    let success = owner
        .install_fragment_copy(&domain.lease, Box::new([]), transit)
        .unwrap_or_else(|_| panic!("a native Fragment binary must install"));
    let manifest_after = fragments.manifest_domain.conservation();
    assert_eq!(
        manifest_after.acquired.binary,
        manifest_before.acquired.binary + 1
    );
    assert_eq!(
        manifest_after.released.binary,
        manifest_before.released.binary + 1
    );
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    let projection = owner_projection_state(&success.owner);
    let DescriptorProjectionState::BinaryLease {
        root_identity: observed_root,
        retained_bytes,
        generation,
        ..
    } = projection.descriptors[0]
    else {
        panic!("the imported native owner must live in the support slot")
    };
    assert_eq!(observed_root, root_identity);
    assert_eq!(retained_bytes, 65);
    assert_eq!(generation, BinaryLeaseGeneration::Young);
    drop(native);
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    success.owner.close();
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

#[test]
fn fragment_heap_copy_final_b5_close_contains_hostile_native_owner() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let drops = Arc::new(AtomicUsize::new(0));
    let payload_before = test_lifecycle().hostile_panic_payload_drops;
    let manifest_before = fragments.manifest_domain.conservation();
    let fragment = fragments.sealed_leased_binary(
        BinaryStorage::native_resource(panicking_native_binary_lease(Arc::clone(&drops))),
        ObjectKind::Binary,
        8_192,
        0,
        1,
    );
    let transit = owner
        .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
        .unwrap();
    let success = owner
        .install_fragment_copy(&domain.lease, Box::new([]), transit)
        .unwrap_or_else(|_| panic!("the hostile native owner must install"));
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    assert_eq!(
        test_lifecycle().hostile_panic_payload_drops - payload_before,
        0
    );
    let manifest_after = fragments.manifest_domain.conservation();
    assert_eq!(
        manifest_after.acquired.binary,
        manifest_before.acquired.binary + 1
    );
    assert_eq!(
        manifest_after.released.binary,
        manifest_before.released.binary + 1
    );
    let before = test_lifecycle();
    success.owner.close();
    let after = test_lifecycle();
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    assert_eq!(
        test_lifecycle().hostile_panic_payload_drops - payload_before,
        0
    );
    assert_eq!(after.allocations, before.allocations);
    assert_eq!(after.deallocations, before.deallocations + 1);
    assert_eq!(
        after.close_terminalizations,
        before.close_terminalizations + 1
    );
    assert_eq!(
        after.initialized_records_dropped, before.initialized_records_dropped,
        "the hostile record is attempted but cannot report completed Drop"
    );
}

#[test]
pub(super) fn fragment_heap_copy_writable_and_repacked_charges_survive_grow_and_collect() {
    let domain = Domain::new();
    for (storage, bit_len, expected_charge) in [
        (
            BinaryOwnerLease::try_from_storage(BinaryStorage::writable(256))
                .ok()
                .unwrap(),
            0_u64,
            256_usize,
        ),
        (
            BinaryOwnerLease::try_from_storage(writable_binary_storage(256, 512))
                .ok()
                .unwrap(),
            512,
            64,
        ),
        (
            BinaryOwnerLease::try_from_storage(writable_binary_storage(256, 512))
                .ok()
                .unwrap()
                .try_repacked_retaining_root(vec![0x4c; 65])
                .ok()
                .unwrap(),
            520,
            64,
        ),
    ] {
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let root_identity = storage.root_identity();
        let fragment = fragments.sealed_binary_owner(storage, ObjectKind::Binary, bit_len, 0, 1);
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let success = owner
            .install_fragment_copy(&domain.lease, Box::new([]), transit)
            .unwrap_or_else(|_| panic!("the frozen owner form must install"));
        let descriptor = owner_projection_state(&success.owner).descriptor;
        let grown = success
            .owner
            .grow_stopped(
                success.exported_roots,
                B5Growth {
                    young_capacity: descriptor.young_capacity + 1,
                    old_capacity: descriptor.old_capacity,
                    cold_capacity: descriptor.cold_capacity + 1,
                },
            )
            .ok()
            .expect("the imported lease must survive stopped growth");
        let collected = grown
            .owner
            .collect_stopped(grown.roots)
            .ok()
            .expect("the imported lease must survive stopped collection");
        let projection = owner_projection_state(&collected.owner);
        assert_eq!(projection.descriptor.young_len, 6);
        assert_eq!(projection.descriptor.cold_len, 1);
        let DescriptorProjectionState::BinaryLease {
            root_identity: observed_root,
            retained_bytes,
            generation,
            ..
        } = projection.descriptors[0]
        else {
            panic!("the imported owner must remain a binary lease")
        };
        assert_eq!(observed_root, root_identity);
        assert_eq!(retained_bytes, expected_charge);
        assert_eq!(generation, BinaryLeaseGeneration::Young);
        assert_eq!(
            collected.owner.scan_binary_vheap(&collected.roots).unwrap(),
            B5BinaryVHeapScan {
                young_words: expected_charge / BEAM_WORD_BYTES,
                young_leases: 1,
                ..Default::default()
            }
        );
        collected.owner.close();
    }
}

#[test]
fn fragment_heap_copy_one_root_plans_many_distinct_binary_loci_iteratively() {
    const COUNT: usize = 257;

    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let bytes: Arc<[u8]> = Arc::from(vec![0x39; 65]);
    let storage = BinaryStorage::ordinary(Arc::clone(&bytes));
    let expected_root = storage.refc_info().id;
    let manifest_before = fragments.manifest_domain.conservation();
    let fragment = fragments.sealed_many_leased_binaries(storage, COUNT);
    let transit = owner
        .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
        .unwrap();
    let success = owner
        .install_fragment_copy(&domain.lease, Box::new([]), transit)
        .unwrap_or_else(|_| panic!("one root with many binary descendants must install"));
    assert_eq!(success.exported_roots.len(), 1);
    let projection = owner_projection_state(&success.owner);
    assert_eq!(projection.descriptor.cold_len, COUNT);
    assert_eq!(projection.descriptor.young_len, 1 + COUNT + COUNT * 6);
    assert_eq!(
        projection
            .descriptors
            .iter()
            .filter(|descriptor| matches!(
                descriptor,
                DescriptorProjectionState::BinaryLease { .. }
            ))
            .count(),
        COUNT
    );
    for (index, descriptor) in projection.descriptors.iter().enumerate() {
        let DescriptorProjectionState::BinaryLease {
            reference,
            root_identity,
            retained_bytes,
            generation,
            ..
        } = descriptor
        else {
            panic!("each discovered locus must own one support descriptor")
        };
        assert_eq!(reference.one_based_slot.get() as usize, index + 1);
        assert_eq!(*root_identity, expected_root);
        assert_eq!(*retained_bytes, 65);
        assert_eq!(*generation, BinaryLeaseGeneration::Young);
    }
    assert_eq!(
        success
            .owner
            .scan_binary_vheap(&success.exported_roots)
            .unwrap(),
        B5BinaryVHeapScan {
            young_words: COUNT * (65 / BEAM_WORD_BYTES),
            young_leases: COUNT,
            ..Default::default()
        }
    );
    let manifest_after = fragments.manifest_domain.conservation();
    assert_eq!(
        manifest_after.acquired.binary,
        manifest_before.acquired.binary + COUNT as u64
    );
    assert_eq!(
        manifest_after.released.binary,
        manifest_before.released.binary + COUNT as u64
    );
    assert_eq!(Arc::strong_count(&bytes), COUNT + 1);
    drop(bytes);
    success.owner.close();
}

#[test]
pub(super) fn fragment_heap_copy_success_and_cancellation_retire_exactly_once() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let identity = owner.root_scan_identity(&domain.lease).unwrap();
    let owner_generation = owner.owner_identity().unwrap().0;
    let before = fragments.fragment_domain.lifecycle_snapshot();
    let (fragment, probe) = fragments.sealed_tuple(&[11, 22]);
    let transit = owner
        .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
        .unwrap();
    assert!(probe.upgrade().is_some());
    let success = match owner.install_fragment_copy(&domain.lease, Box::new([]), transit) {
        Ok(success) => success,
        Err(_) => panic!("closed Fragment copy must install"),
    };
    assert_eq!(success.owner.owner_identity().unwrap().0, owner_generation);
    assert!(!identity.same_publication(&success.owner.root_scan_identity(&domain.lease).unwrap()));
    assert!(success.existing_roots.is_empty());
    assert_eq!(success.exported_roots.len(), 1);
    let candidate = LiveB5Source::open(&success.owner).unwrap();
    let DecodedExecutionWord::Direct(reference) = success.exported_roots[0].decode().unwrap()
    else {
        panic!("tuple root must be direct");
    };
    let (space, index, kind) = candidate
        .direct_coordinate(reference, RelocationWordLocation::Root(0))
        .unwrap();
    assert_eq!(
        (space, index, kind),
        (DirectSpace::Young, 0, DirectKind::Boxed)
    );
    assert_eq!(
        candidate
            .word(space, 1)
            .unwrap()
            .decode_execution()
            .unwrap(),
        ExecutionWord::small(11).unwrap()
    );
    assert_eq!(
        candidate
            .word(space, 2)
            .unwrap()
            .decode_execution()
            .unwrap(),
        ExecutionWord::small(22).unwrap()
    );
    assert_eq!(
        fragments.fragment_domain.lifecycle_snapshot().retirements,
        before.retirements + 1
    );
    assert!(probe.upgrade().is_none());

    let (fragment, cancel_probe) = fragments.sealed_tuple(&[33]);
    let transit = success
        .owner
        .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
        .unwrap();
    let retirements = fragments.fragment_domain.lifecycle_snapshot().retirements;
    drop(transit);
    assert_eq!(
        fragments.fragment_domain.lifecycle_snapshot().retirements,
        retirements + 1
    );
    assert!(cancel_probe.upgrade().is_none());
    drop(success.owner);
}

#[test]
fn production_fragment_batch_install_rewrites_existing_roots_and_publishes_aliases_once() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: direct_input_with_capacity(0, 4, DirectStartShape::Boxed),
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            descriptor_capacity: 0,
        },
    )
    .unwrap();
    let (existing_fragment, existing_probe) = fragments.sealed_two_root_alias_graph();
    let transit = owner
        .prepare_fragment_heap_copy_transit(&domain.lease, existing_fragment)
        .unwrap();
    let initial = owner
        .install_fragment_copy(&domain.lease, Box::new([]), transit)
        .unwrap_or_else(|_| panic!("fixture root must install"));
    let mut owner = initial.owner;
    let stale_existing = initial.exported_roots.clone();
    let existing_roots = initial.exported_roots;
    assert_eq!(existing_roots.len(), 2);
    assert!(existing_probe.upgrade().is_none());

    let before = fragments.fragment_domain.lifecycle_snapshot();
    let (message, probe) = fragments.sealed_two_root_alias_graph();
    let commit = owner
        .install_fragment_root_batch(
            &domain.lease,
            existing_roots,
            message,
            2,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();

    assert_eq!(commit.exported_roots.len(), 2);
    assert_eq!(commit.report.exported_roots, 2);
    assert_eq!(commit.report.replacement_young_binary_words, 0);
    assert_eq!(commit.report.replacement_old_binary_words, 0);
    assert_eq!(commit.report.imported_young_binary_words, 0);
    assert_eq!(commit.report.imported_young_binary_leases, 0);
    assert!(!commit.retirement_incident);
    assert!(probe.upgrade().is_none());
    assert_eq!(
        fragments.fragment_domain.lifecycle_snapshot().retirements,
        before.retirements + 1
    );

    let existing_roots = &commit.rewritten_existing_roots;
    let identity = owner.root_scan_identity(&domain.lease).unwrap();
    owner
        .shallow_validate_root_word(&identity, existing_roots[0])
        .unwrap();
    for stale in stale_existing {
        assert!(
            owner.shallow_validate_root_word(&identity, stale).is_err(),
            "every preexisting direct root must be rewritten with the replacement owner"
        );
    }
    for rewritten in existing_roots.iter().copied() {
        owner
            .shallow_validate_root_word(&identity, rewritten)
            .unwrap();
    }
    let source = LiveB5Source::open(&owner).unwrap();
    let DecodedExecutionWord::Direct(tuple) = commit.exported_roots[0].decode().unwrap() else {
        panic!("payload root must be a tuple")
    };
    let (space, index, kind) = source
        .direct_coordinate(tuple, RelocationWordLocation::Root(0))
        .unwrap();
    assert_eq!(kind, DirectKind::Boxed);
    let child = source
        .word(space, index + 1)
        .unwrap()
        .decode_execution()
        .unwrap();
    assert_eq!(child, commit.exported_roots[1]);
    owner.close();
}

#[test]
fn production_fragment_batch_and_collection_allocation_faults_restore_exact_inputs() {
    {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let (existing_fragment, existing_probe) = fragments.sealed_two_root_alias_graph();
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, existing_fragment)
            .unwrap();
        let initial = owner
            .install_fragment_copy(&domain.lease, Box::new([]), transit)
            .unwrap_or_else(|_| panic!("fixture roots must install"));
        let mut owner = initial.owner;
        let existing_roots = initial.exported_roots;
        assert_eq!(existing_roots.len(), 2);
        assert!(existing_probe.upgrade().is_none());
        let owner_before = owner_projection_state(&owner);
        let retirements = fragments.fragment_domain.lifecycle_snapshot().retirements;
        let (message, probe) = fragments.sealed_two_root_alias_graph();

        let failure = owner
            .install_fragment_root_batch_with_fault(
                &domain.lease,
                existing_roots,
                message,
                2,
                RegionSetFragmentInstallVHeapBase::default(),
                FragmentHeapCopyFaultPoint::BeforeSwap,
            )
            .unwrap_err();
        assert_eq!(
            failure.rejection,
            RegionSetFragmentInstallRejection::PreparationPanicked
        );
        assert!(!failure.retirement_incident);
        assert_eq!(owner_projection_state(&owner), owner_before);
        assert_eq!(
            fragments.fragment_domain.lifecycle_snapshot().retirements,
            retirements + 1
        );
        assert!(probe.upgrade().is_none());
        owner.close();
    }

    {
        let domain = Domain::new();
        let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let mut roots = [ExecutionWord::small(43).unwrap(), ExecutionWord::nil()];
        let roots_before = roots;
        let owner_before = owner_projection_state(&owner);
        arm_exact_box_overcapacity_fault();
        assert_eq!(
            owner
                .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Full, &mut roots,)
                .unwrap_err(),
            RegionSetCollectionRejection::AllocationFailure
        );
        assert_eq!(roots, roots_before);
        assert_eq!(owner_projection_state(&owner), owner_before);
        owner.close();
    }
}

#[test]
fn fragment_heap_copy_binding_rejections_and_receiver_loss_retire_once() {
    let _ = <PhantomData<FragmentHeapCopyDestination> as AmbiguousIfSend<_>>::proof;
    let _ = <PhantomData<FragmentHeapCopyDestination> as AmbiguousIfSync<_>>::proof;
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);

    let source_owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let destination_owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let destination_before = owner_projection_state(&destination_owner);
    let roots = vec![ExecutionWord::small(31).unwrap()].into_boxed_slice();
    let roots_ptr = roots.as_ptr();
    let (fragment, probe) = fragments.sealed_tuple(&[1]);
    let transit = source_owner
        .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
        .unwrap();
    let retirements = fragments.fragment_domain.lifecycle_snapshot().retirements;
    let private_before = fragments
        .fragment_domain
        .fragment_heap_copy_lifecycle_snapshot();
    let failure = destination_owner
        .install_fragment_copy(&domain.lease, roots, transit)
        .err()
        .expect("a sibling owner generation cannot consume the binding");
    assert_eq!(
        failure.rejection,
        FragmentHeapCopyRejection::Admission(FragmentHeapCopyAdmissionRejection::Binding(
            FragmentHeapCopyBindingRejection::OwnerGenerationMismatch,
        ),)
    );
    assert_eq!(owner_projection_state(&failure.owner), destination_before);
    assert_eq!(failure.existing_roots.as_ptr(), roots_ptr);
    assert_eq!(
        fragments
            .fragment_domain
            .fragment_heap_copy_lifecycle_snapshot()
            .owner_generation_rejections,
        private_before.owner_generation_rejections + 1
    );
    assert!(probe.upgrade().is_none());
    assert_eq!(
        fragments.fragment_domain.lifecycle_snapshot().retirements,
        retirements + 1
    );
    source_owner.close();
    failure.owner.close();

    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let (fragment, probe) = fragments.sealed_tuple(&[2]);
    let transit = owner
        .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
        .unwrap();
    owner.advance_scope_epoch_for_test(&domain.lease).unwrap();
    let before = owner_projection_state(&owner);
    let roots = vec![ExecutionWord::small(32).unwrap()].into_boxed_slice();
    let roots_ptr = roots.as_ptr();
    let retirements = fragments.fragment_domain.lifecycle_snapshot().retirements;
    let private_before = fragments
        .fragment_domain
        .fragment_heap_copy_lifecycle_snapshot();
    let failure = owner
        .install_fragment_copy(&domain.lease, roots, transit)
        .err()
        .expect("an advanced scope epoch cannot consume the old binding");
    assert_eq!(
        failure.rejection,
        FragmentHeapCopyRejection::Admission(FragmentHeapCopyAdmissionRejection::Binding(
            FragmentHeapCopyBindingRejection::ScopeEpochMismatch,
        ),)
    );
    assert_eq!(owner_projection_state(&failure.owner), before);
    assert_eq!(failure.existing_roots.as_ptr(), roots_ptr);
    assert_eq!(
        fragments
            .fragment_domain
            .fragment_heap_copy_lifecycle_snapshot()
            .scope_epoch_rejections,
        private_before.scope_epoch_rejections + 1
    );
    assert!(probe.upgrade().is_none());
    assert_eq!(
        fragments.fragment_domain.lifecycle_snapshot().retirements,
        retirements + 1
    );
    failure.owner.close();

    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let foreign = Domain::new();
    let before = owner_projection_state(&owner);
    let roots = vec![ExecutionWord::small(33).unwrap()].into_boxed_slice();
    let roots_ptr = roots.as_ptr();
    let (fragment, probe) = fragments.sealed_tuple(&[3]);
    let transit = owner
        .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
        .unwrap();
    let retirements = fragments.fragment_domain.lifecycle_snapshot().retirements;
    let private_before = fragments
        .fragment_domain
        .fragment_heap_copy_lifecycle_snapshot();
    let failure = owner
        .install_fragment_copy(&foreign.lease, roots, transit)
        .err()
        .expect("a foreign term-domain lease cannot consume the binding");
    assert_eq!(
        failure.rejection,
        FragmentHeapCopyRejection::TermDomain(TermDomainClockRejection::DomainMismatch)
    );
    assert_eq!(owner_projection_state(&failure.owner), before);
    assert_eq!(failure.existing_roots.as_ptr(), roots_ptr);
    assert_eq!(
        fragments
            .fragment_domain
            .fragment_heap_copy_lifecycle_snapshot()
            .domain_rejections,
        private_before.domain_rejections + 1
    );
    assert!(probe.upgrade().is_none());
    assert_eq!(
        fragments.fragment_domain.lifecycle_snapshot().retirements,
        retirements + 1
    );
    failure.owner.close();

    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let (fragment, probe) = fragments.sealed_tuple(&[4]);
    let transit = owner
        .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
        .unwrap();
    let retirements = fragments.fragment_domain.lifecycle_snapshot().retirements;
    std::thread::scope(|scope| {
        scope
            .spawn(move || {
                arm_fragment_heap_copy_retire_panic_for_test();
                drop(transit);
            })
            .join()
            .expect("receiver-loss retirement panic must be contained");
    });
    assert!(probe.upgrade().is_none());
    assert_eq!(
        fragments.fragment_domain.lifecycle_snapshot().retirements,
        retirements + 1
    );
    owner.close();

    let foreign_fragments = HamtFragmentDomain::new(&foreign.vm);
    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let fragment = foreign_fragments.sealed_identity_roots();
    let retirements = foreign_fragments
        .fragment_domain
        .lifecycle_snapshot()
        .retirements;
    let vm_rejections = foreign_fragments
        .fragment_domain
        .lifecycle_snapshot()
        .transfer_vm_rejections;
    let rejection = owner
        .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
        .err()
        .expect("a foreign Fragment VM must reject before transit");
    assert_eq!(
        rejection.rejection,
        FragmentHeapCopyRejection::Transfer(UniqueFragmentTransferRejection::DestinationVmMismatch,)
    );
    assert_eq!(rejection.retirement_incident, None);
    assert_eq!(
        foreign_fragments
            .fragment_domain
            .lifecycle_snapshot()
            .retirements,
        retirements + 1
    );
    assert_eq!(
        foreign_fragments
            .fragment_domain
            .lifecycle_snapshot()
            .transfer_vm_rejections,
        vm_rejections + 1
    );
    owner.close();
}

#[test]
fn fragment_heap_copy_closing_destination_preserves_owner_and_retires_source() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let before = owner_projection_state(&owner);
    let roots = vec![ExecutionWord::small(34).unwrap()].into_boxed_slice();
    let roots_ptr = roots.as_ptr();
    let (fragment, probe) = fragments.sealed_tuple(&[6]);
    let transit = owner
        .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
        .unwrap();
    let retirements = fragments.fragment_domain.lifecycle_snapshot().retirements;
    domain.owner.begin_close();
    let failure = owner
        .install_fragment_copy(&domain.lease, roots, transit)
        .err()
        .expect("a closing term domain cannot install a Fragment");
    assert_eq!(
        failure.rejection,
        FragmentHeapCopyRejection::TermDomain(TermDomainClockRejection::Closing)
    );
    assert_eq!(owner_projection_state(&failure.owner), before);
    assert_eq!(failure.existing_roots.as_ptr(), roots_ptr);
    assert!(probe.upgrade().is_none());
    assert_eq!(
        fragments.fragment_domain.lifecycle_snapshot().retirements,
        retirements + 1
    );
    failure.owner.close();
}

#[test]
fn fragment_heap_copy_vm_terminal_preserves_owner_and_retires_source() {
    let mut domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let before = owner_projection_state(&owner);
    let roots = vec![ExecutionWord::small(35).unwrap()].into_boxed_slice();
    let roots_ptr = roots.as_ptr();
    let (fragment, probe) = fragments.sealed_tuple(&[7]);
    let transit = owner
        .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
        .unwrap();
    let retirements = fragments.fragment_domain.lifecycle_snapshot().retirements;
    let private_before = fragments
        .fragment_domain
        .fragment_heap_copy_lifecycle_snapshot();
    domain.terminalize_vm();
    let failure = owner
        .install_fragment_copy(&domain.lease, roots, transit)
        .err()
        .expect("a VM-terminal destination cannot install a Fragment");
    assert_eq!(
        failure.rejection,
        FragmentHeapCopyRejection::TermDomain(TermDomainClockRejection::VmIdentityTerminal,)
    );
    assert_eq!(owner_projection_state(&failure.owner), before);
    assert_eq!(failure.existing_roots.as_ptr(), roots_ptr);
    assert!(probe.upgrade().is_none());
    assert_eq!(
        fragments.fragment_domain.lifecycle_snapshot().retirements,
        retirements + 1
    );
    assert_eq!(
        fragments
            .fragment_domain
            .fragment_heap_copy_lifecycle_snapshot()
            .destination_terminal_rejections,
        private_before.destination_terminal_rejections + 1
    );
    failure.owner.close();
}

#[test]
fn fragment_heap_copy_contains_source_retirement_panics_at_every_terminal() {
    {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let projection = owner_projection_state(&owner);
        let (fragment, probe) = fragments.sealed_tuple(&[71]);
        let before = fragments.fragment_domain.lifecycle_snapshot();
        let private_before = fragments
            .fragment_domain
            .fragment_heap_copy_lifecycle_snapshot();
        domain.owner.begin_close();
        arm_fragment_heap_copy_retire_panic_for_test();
        let failure = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .err()
            .expect("a closing destination rejects before transit");
        assert_eq!(
            failure.rejection,
            FragmentHeapCopyRejection::TermDomain(TermDomainClockRejection::Closing)
        );
        assert_eq!(
            failure.retirement_incident,
            Some(B5RetirementIncident::FragmentSource)
        );
        assert_eq!(owner_projection_state(&owner), projection);
        let after = fragments.fragment_domain.lifecycle_snapshot();
        let private_after = fragments
            .fragment_domain
            .fragment_heap_copy_lifecycle_snapshot();
        assert_eq!(after.admission_attempts, before.admission_attempts + 1);
        assert_eq!(after.admitted_candidates, before.admitted_candidates);
        assert_eq!(after.retirements, before.retirements + 1);
        assert_eq!(
            private_after.admission_attempts,
            private_before.admission_attempts + 1
        );
        assert_eq!(
            private_after.destination_terminal_rejections,
            private_before.destination_terminal_rejections + 1
        );
        assert!(probe.upgrade().is_none());
        owner.close();
    }

    {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let projection = owner_projection_state(&owner);
        let (fragment, probe) = fragments.sealed_tuple(&[70]);
        let before = fragments.fragment_domain.lifecycle_snapshot();
        arm_fragment_heap_copy_transfer_panic_for_test();
        arm_fragment_heap_copy_retire_panic_for_test();
        let failure = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .err()
            .expect("a transfer accounting unwind becomes a typed terminal");
        assert_eq!(
            failure.rejection,
            FragmentHeapCopyRejection::Admission(
                FragmentHeapCopyAdmissionRejection::AccountingPanicked,
            )
        );
        assert_eq!(
            failure.retirement_incident,
            Some(B5RetirementIncident::FragmentSource)
        );
        assert_eq!(owner_projection_state(&owner), projection);
        assert_eq!(
            fragments.fragment_domain.lifecycle_snapshot().retirements,
            before.retirements + 1
        );
        assert!(probe.upgrade().is_none());
        owner.close();
    }

    {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let source_owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let destination_owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let projection = owner_projection_state(&destination_owner);
        let roots = vec![ExecutionWord::small(72).unwrap()].into_boxed_slice();
        let roots_ptr = roots.as_ptr();
        let (fragment, probe) = fragments.sealed_tuple(&[72]);
        let transit = source_owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let before = fragments.fragment_domain.lifecycle_snapshot();
        let private_before = fragments
            .fragment_domain
            .fragment_heap_copy_lifecycle_snapshot();
        arm_fragment_heap_copy_retire_panic_for_test();
        let failure = destination_owner
            .install_fragment_copy(&domain.lease, roots, transit)
            .err()
            .expect("a sibling owner binding rejects admission");
        assert_eq!(
            failure.rejection,
            FragmentHeapCopyRejection::Admission(FragmentHeapCopyAdmissionRejection::Binding(
                FragmentHeapCopyBindingRejection::OwnerGenerationMismatch,
            ),)
        );
        assert_eq!(
            failure.retirement_incident,
            Some(B5RetirementIncident::FragmentSource)
        );
        assert_eq!(owner_projection_state(&failure.owner), projection);
        assert_eq!(failure.existing_roots.as_ptr(), roots_ptr);
        assert_eq!(
            failure.existing_roots.as_ref(),
            &[ExecutionWord::small(72).unwrap()]
        );
        let after = fragments.fragment_domain.lifecycle_snapshot();
        let private_after = fragments
            .fragment_domain
            .fragment_heap_copy_lifecycle_snapshot();
        assert_eq!(after.admission_attempts, before.admission_attempts + 1);
        assert_eq!(after.admitted_candidates, before.admitted_candidates);
        assert_eq!(after.retirements, before.retirements + 1);
        assert_eq!(
            private_after.owner_generation_rejections,
            private_before.owner_generation_rejections + 1
        );
        assert!(probe.upgrade().is_none());
        source_owner.close();
        failure.owner.close();
    }

    {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let source_owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let destination_owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let projection = owner_projection_state(&destination_owner);
        let roots = vec![ExecutionWord::small(77).unwrap()].into_boxed_slice();
        let roots_ptr = roots.as_ptr();
        let (fragment, probe) = fragments.sealed_tuple(&[77]);
        let transit = source_owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let before = fragments.fragment_domain.lifecycle_snapshot();
        arm_fragment_heap_copy_rejection_panic_for_test();
        arm_fragment_heap_copy_retire_panic_for_test();
        let failure = destination_owner
            .install_fragment_copy(&domain.lease, roots, transit)
            .err()
            .expect("rejection accounting unwind becomes an accounting terminal");
        assert_eq!(
            failure.rejection,
            FragmentHeapCopyRejection::Admission(
                FragmentHeapCopyAdmissionRejection::AccountingPanicked,
            )
        );
        assert_eq!(
            failure.retirement_incident,
            Some(B5RetirementIncident::FragmentSource)
        );
        assert_eq!(owner_projection_state(&failure.owner), projection);
        assert_eq!(failure.existing_roots.as_ptr(), roots_ptr);
        assert_eq!(
            fragments.fragment_domain.lifecycle_snapshot().retirements,
            before.retirements + 1
        );
        assert!(probe.upgrade().is_none());
        source_owner.close();
        failure.owner.close();
    }

    {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let projection = owner_projection_state(&owner);
        let roots = vec![ExecutionWord::small(76).unwrap()].into_boxed_slice();
        let roots_ptr = roots.as_ptr();
        let (fragment, probe) = fragments.sealed_tuple(&[76]);
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let before = fragments.fragment_domain.lifecycle_snapshot();
        domain.owner.begin_close();
        arm_fragment_heap_copy_admission_panic_for_test();
        arm_fragment_heap_copy_retire_panic_for_test();
        let failure = owner
            .install_fragment_copy(&domain.lease, roots, transit)
            .err()
            .expect("destination-clock accounting unwind remains failure-atomic");
        assert_eq!(
            failure.rejection,
            FragmentHeapCopyRejection::Admission(
                FragmentHeapCopyAdmissionRejection::AccountingPanicked,
            )
        );
        assert_eq!(
            failure.retirement_incident,
            Some(B5RetirementIncident::FragmentSource)
        );
        assert_eq!(owner_projection_state(&failure.owner), projection);
        assert_eq!(failure.existing_roots.as_ptr(), roots_ptr);
        assert_eq!(
            failure.existing_roots.as_ref(),
            &[ExecutionWord::small(76).unwrap()]
        );
        assert_eq!(
            fragments.fragment_domain.lifecycle_snapshot().retirements,
            before.retirements + 1
        );
        assert!(probe.upgrade().is_none());
        failure.owner.close();
    }

    {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let projection = owner_projection_state(&owner);
        let roots = vec![ExecutionWord::small(75).unwrap()].into_boxed_slice();
        let roots_ptr = roots.as_ptr();
        let (fragment, probe) = fragments.sealed_tuple(&[75]);
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let before = fragments.fragment_domain.lifecycle_snapshot();
        let private_before = fragments
            .fragment_domain
            .fragment_heap_copy_lifecycle_snapshot();
        arm_fragment_heap_copy_admission_panic_for_test();
        arm_fragment_heap_copy_retire_panic_for_test();
        let failure = owner
            .install_fragment_copy(&domain.lease, roots, transit)
            .err()
            .expect("an admission unwind becomes a typed consuming rejection");
        assert_eq!(
            failure.rejection,
            FragmentHeapCopyRejection::Admission(
                FragmentHeapCopyAdmissionRejection::AccountingPanicked,
            )
        );
        assert_eq!(
            failure.retirement_incident,
            Some(B5RetirementIncident::FragmentSource)
        );
        assert_eq!(owner_projection_state(&failure.owner), projection);
        assert_eq!(failure.existing_roots.as_ptr(), roots_ptr);
        assert_eq!(
            failure.existing_roots.as_ref(),
            &[ExecutionWord::small(75).unwrap()]
        );
        assert_eq!(
            fragments.fragment_domain.lifecycle_snapshot().retirements,
            before.retirements + 1
        );
        assert_eq!(
            fragments
                .fragment_domain
                .fragment_heap_copy_lifecycle_snapshot()
                .accounting_panics,
            private_before.accounting_panics + 1
        );
        assert!(probe.upgrade().is_none());
        failure.owner.close();
    }

    {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let projection = owner_projection_state(&owner);
        let mut unrelated = 0_u64;
        let invalid =
            ExecutionWord::direct(NonNull::from(&mut unrelated), DirectKind::Boxed).unwrap();
        let roots = vec![invalid].into_boxed_slice();
        let roots_ptr = roots.as_ptr();
        let (fragment, probe) = fragments.sealed_tuple(&[73]);
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let before = fragments.fragment_domain.lifecycle_snapshot();
        arm_fragment_heap_copy_retire_panic_for_test();
        let failure = owner
            .install_fragment_copy(&domain.lease, roots, transit)
            .err()
            .expect("an invalid destination root rejects preparation");
        assert_eq!(failure.rejection, FragmentHeapCopyRejection::Destination);
        assert_eq!(
            failure.retirement_incident,
            Some(B5RetirementIncident::FragmentSource)
        );
        assert_eq!(owner_projection_state(&failure.owner), projection);
        assert_eq!(failure.existing_roots.as_ptr(), roots_ptr);
        assert_eq!(failure.existing_roots.as_ref(), &[invalid]);
        let after = fragments.fragment_domain.lifecycle_snapshot();
        assert_eq!(after.admission_attempts, before.admission_attempts + 1);
        assert_eq!(after.admitted_candidates, before.admitted_candidates + 1);
        assert_eq!(after.retirements, before.retirements + 1);
        assert!(probe.upgrade().is_none());
        failure.owner.close();
    }

    {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let (fragment, probe) = fragments.sealed_tuple(&[74]);
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let before = fragments.fragment_domain.lifecycle_snapshot();
        let private_before = fragments
            .fragment_domain
            .fragment_heap_copy_lifecycle_snapshot();
        let success = match owner.install_fragment_copy_with_fault(
            &domain.lease,
            Box::new([]),
            transit,
            FragmentHeapCopyFaultPoint::PanicOnSourceRetirement,
        ) {
            Ok(success) => success,
            Err(_) => panic!("post-commit source retirement panic remains committed"),
        };
        assert_eq!(
            success.retirement_incident,
            Some(B5RetirementIncident::FragmentSource)
        );
        let source = LiveB5Source::open(&success.owner).unwrap();
        let DecodedExecutionWord::Direct(reference) = success.exported_roots[0].decode().unwrap()
        else {
            panic!("committed tuple root remains direct")
        };
        assert_eq!(
            source
                .direct_coordinate(reference, RelocationWordLocation::Root(0))
                .unwrap(),
            (DirectSpace::Young, 0, DirectKind::Boxed)
        );
        let after = fragments.fragment_domain.lifecycle_snapshot();
        let private_after = fragments
            .fragment_domain
            .fragment_heap_copy_lifecycle_snapshot();
        assert_eq!(after.admission_attempts, before.admission_attempts + 1);
        assert_eq!(after.admitted_candidates, before.admitted_candidates + 1);
        assert_eq!(after.retirements, before.retirements + 1);
        assert_eq!(
            private_after.admitted_sources,
            private_before.admitted_sources + 1
        );
        assert!(probe.upgrade().is_none());
        success.owner.close();
    }
}

#[test]
pub(super) fn fragment_heap_copy_rejection_preserves_destination_and_retires_source() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let original_identity = owner.owner_identity().unwrap();
    let original_bytes = owner.requested_bytes().unwrap();
    let original_projection = owner_projection_state(&owner);
    let foreign = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let foreign_word = foreign
        .direct_address_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap_err();
    assert!(matches!(foreign_word, B5RelocationRejection::Source(_)));
    let mut unrelated = 0_u64;
    let invalid = ExecutionWord::direct(NonNull::from(&mut unrelated), DirectKind::Boxed).unwrap();
    let (fragment, probe) = fragments.sealed_tuple(&[44]);
    let transit = owner
        .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
        .unwrap();
    let retirements = fragments.fragment_domain.lifecycle_snapshot().retirements;
    let roots = vec![invalid].into_boxed_slice();
    let roots_ptr = roots.as_ptr();
    let failure = match owner.install_fragment_copy(&domain.lease, roots, transit) {
        Ok(_) => panic!("foreign destination root must reject"),
        Err(failure) => failure,
    };
    assert_eq!(failure.owner.owner_identity().unwrap(), original_identity);
    assert_eq!(failure.owner.requested_bytes().unwrap(), original_bytes);
    assert_eq!(owner_projection_state(&failure.owner), original_projection);
    assert_eq!(failure.existing_roots.as_ptr(), roots_ptr);
    assert_eq!(failure.existing_roots.as_ref(), &[invalid]);
    assert_eq!(failure.rejection, FragmentHeapCopyRejection::Destination);
    assert_eq!(
        fragments.fragment_domain.lifecycle_snapshot().retirements,
        retirements + 1
    );
    assert!(probe.upgrade().is_none());
    drop(foreign);
    drop(failure.owner);
}

#[test]
pub(super) fn fragment_heap_copy_faults_preserve_destination_and_retire_source() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let mut faults = vec![
        FragmentHeapCopyFaultPoint::BeforePlanning,
        FragmentHeapCopyFaultPoint::AfterPlanning,
        FragmentHeapCopyFaultPoint::AfterCandidateValidation,
        FragmentHeapCopyFaultPoint::BeforeFinalMatch,
        FragmentHeapCopyFaultPoint::BeforeSwap,
    ];
    faults.extend((1..=6).map(FragmentHeapCopyFaultPoint::AfterImportedWord));
    faults.extend((1..=2).flat_map(|index| {
        [
            FragmentHeapCopyFaultPoint::AfterImportedRecord(index),
            FragmentHeapCopyFaultPoint::AfterImportedSlot(index),
        ]
    }));
    faults.extend((1..=2).map(FragmentHeapCopyFaultPoint::AfterImportedStartByte));
    faults.extend((1..=5).map(FragmentHeapCopyFaultPoint::AfterExportedRoot));
    for fault in faults {
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let identity = owner.owner_identity().unwrap();
        let bytes = owner.requested_bytes().unwrap();
        let projection = owner_projection_state(&owner);
        let roots = vec![ExecutionWord::small(91).unwrap()].into_boxed_slice();
        let roots_ptr = roots.as_ptr();
        let fragment = fragments.sealed_alias_numeric_graph();
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let retirements = fragments.fragment_domain.lifecycle_snapshot().retirements;
        let physical_before = test_lifecycle();
        let failure =
            match owner.install_fragment_copy_with_fault(&domain.lease, roots, transit, fault) {
                Ok(_) => panic!("fault {fault:?} must reject before publication"),
                Err(failure) => failure,
            };
        assert_eq!(
            failure.rejection,
            FragmentHeapCopyRejection::Injected(fault)
        );
        assert_eq!(failure.owner.owner_identity().unwrap(), identity);
        assert_eq!(failure.owner.requested_bytes().unwrap(), bytes);
        assert_eq!(owner_projection_state(&failure.owner), projection);
        assert_eq!(failure.existing_roots.as_ptr(), roots_ptr);
        assert_eq!(
            failure.existing_roots.as_ref(),
            &[ExecutionWord::small(91).unwrap()]
        );
        assert_eq!(
            fragments.fragment_domain.lifecycle_snapshot().retirements,
            retirements + 1
        );
        let physical_after = test_lifecycle();
        assert_eq!(
            physical_after.fragment_copy_commits,
            physical_before.fragment_copy_commits
        );
        assert_eq!(
            physical_after.allocations - physical_before.allocations,
            physical_after.deallocations - physical_before.deallocations
        );
        let expected_drops = match fault {
            FragmentHeapCopyFaultPoint::AfterImportedRecord(1)
            | FragmentHeapCopyFaultPoint::AfterImportedSlot(1) => 1,
            FragmentHeapCopyFaultPoint::AfterImportedRecord(2)
            | FragmentHeapCopyFaultPoint::AfterImportedSlot(2)
            | FragmentHeapCopyFaultPoint::AfterImportedStartByte(_)
            | FragmentHeapCopyFaultPoint::AfterExportedRoot(_)
            | FragmentHeapCopyFaultPoint::AfterCandidateValidation
            | FragmentHeapCopyFaultPoint::BeforeFinalMatch
            | FragmentHeapCopyFaultPoint::BeforeSwap => 2,
            _ => 0,
        };
        assert_eq!(
            physical_after.initialized_records_dropped
                - physical_before.initialized_records_dropped,
            expected_drops
        );
        drop(failure.owner);
    }
}

#[test]
pub(super) fn fragment_heap_copy_identity_faults_are_import_relative_on_inhabited_owner() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let faults = (1..=8)
        .map(FragmentHeapCopyFaultPoint::AfterImportedWord)
        .chain((1..=3).flat_map(|ordinal| {
            [
                FragmentHeapCopyFaultPoint::AfterImportedRecord(ordinal),
                FragmentHeapCopyFaultPoint::AfterImportedSlot(ordinal),
            ]
        }))
        .chain((1..=3).map(FragmentHeapCopyFaultPoint::AfterImportedStartByte));
    for fault in faults {
        let owner = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young: direct_input_with_capacity(3, 7, DirectStartShape::Boxed),
                old: direct_input_with_capacity(2, 5, DirectStartShape::Cons),
                resident_descriptors: vec![Some(float(1.25))].into_boxed_slice(),
                descriptor_capacity: 5,
            },
        )
        .unwrap();
        let projection = owner_projection_state(&owner);
        let roots = vec![
            owner
                .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
                .unwrap(),
            ExecutionWord::external(ExternalKind::Boxed, 1, 0).unwrap(),
        ]
        .into_boxed_slice();
        let roots_ptr = roots.as_ptr();
        let transit = owner
            .prepare_fragment_heap_copy_transit(
                &domain.lease,
                fragments.sealed_local_identity_graph(),
            )
            .unwrap();
        let retirements = fragments.fragment_domain.lifecycle_snapshot().retirements;
        let physical_before = test_lifecycle();
        let failure =
            match owner.install_fragment_copy_with_fault(&domain.lease, roots, transit, fault) {
                Ok(_) => panic!("relative inhabited fault {fault:?} must reject"),
                Err(failure) => failure,
            };
        assert_eq!(
            failure.rejection,
            FragmentHeapCopyRejection::Injected(fault)
        );
        assert_eq!(owner_projection_state(&failure.owner), projection);
        assert_eq!(failure.existing_roots.as_ptr(), roots_ptr);
        assert_eq!(
            fragments.fragment_domain.lifecycle_snapshot().retirements,
            retirements + 1
        );
        let physical_after = test_lifecycle();
        assert_eq!(
            physical_after.fragment_copy_commits,
            physical_before.fragment_copy_commits
        );
        assert_eq!(
            physical_after.allocations - physical_before.allocations,
            physical_after.deallocations - physical_before.deallocations
        );
        let expected_record_drops = match fault {
            FragmentHeapCopyFaultPoint::AfterImportedWord(1..=6) => 1,
            FragmentHeapCopyFaultPoint::AfterImportedRecord(ordinal)
            | FragmentHeapCopyFaultPoint::AfterImportedSlot(ordinal) => 1 + ordinal,
            FragmentHeapCopyFaultPoint::AfterImportedWord(7..=8)
            | FragmentHeapCopyFaultPoint::AfterImportedStartByte(_) => 4,
            _ => unreachable!("the inhabited identity fault cohort is closed"),
        };
        assert_eq!(
            physical_after.initialized_records_dropped
                - physical_before.initialized_records_dropped,
            expected_record_drops
        );
        failure.owner.close();
    }
}

#[test]
pub(super) fn fragment_heap_copy_native_record_faults_preserve_inhabited_owner() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let faults = (1..=3)
        .map(
            |child| FragmentHeapCopyFaultPoint::AfterImportedNativeRecordChild { record: 1, child },
        )
        .chain((1..=2).flat_map(|ordinal| {
            [
                FragmentHeapCopyFaultPoint::AfterImportedRecord(ordinal),
                FragmentHeapCopyFaultPoint::AfterImportedSlot(ordinal),
            ]
        }))
        .chain((1..=4).map(FragmentHeapCopyFaultPoint::AfterExportedRoot))
        .chain([
            FragmentHeapCopyFaultPoint::AfterCandidateValidation,
            FragmentHeapCopyFaultPoint::BeforeFinalMatch,
            FragmentHeapCopyFaultPoint::BeforeSwap,
        ]);
    for fault in faults {
        let owner = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young: direct_input_with_capacity(3, 7, DirectStartShape::Boxed),
                old: direct_input_with_capacity(2, 5, DirectStartShape::Cons),
                resident_descriptors: vec![Some(float(1.25))].into_boxed_slice(),
                descriptor_capacity: 4,
            },
        )
        .unwrap();
        let projection = owner_projection_state(&owner);
        let roots = vec![
            owner
                .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
                .unwrap(),
            ExecutionWord::external(ExternalKind::Boxed, 1, 0).unwrap(),
        ]
        .into_boxed_slice();
        let roots_content = roots.clone();
        let roots_ptr = roots.as_ptr();
        let transit = owner
            .prepare_fragment_heap_copy_transit(
                &domain.lease,
                fragments.sealed_native_record_graph(),
            )
            .unwrap();
        let retirements = fragments.fragment_domain.lifecycle_snapshot().retirements;
        let before = test_lifecycle();
        let failure =
            match owner.install_fragment_copy_with_fault(&domain.lease, roots, transit, fault) {
                Ok(_) => panic!("NativeRecord fault {fault:?} must reject before publication"),
                Err(failure) => failure,
            };
        assert_eq!(
            failure.rejection,
            FragmentHeapCopyRejection::Injected(fault)
        );
        assert_eq!(owner_projection_state(&failure.owner), projection);
        assert_eq!(failure.existing_roots.as_ptr(), roots_ptr);
        assert_eq!(failure.existing_roots, roots_content);
        assert_eq!(
            fragments.fragment_domain.lifecycle_snapshot().retirements,
            retirements + 1
        );
        let after = test_lifecycle();
        assert_eq!(after.fragment_copy_commits, before.fragment_copy_commits);
        assert_eq!(
            after.allocations - before.allocations,
            after.deallocations - before.deallocations
        );
        let expected_record_drops = match fault {
            FragmentHeapCopyFaultPoint::AfterImportedNativeRecordChild { .. } => 1,
            FragmentHeapCopyFaultPoint::AfterImportedRecord(ordinal)
            | FragmentHeapCopyFaultPoint::AfterImportedSlot(ordinal) => 1 + ordinal,
            FragmentHeapCopyFaultPoint::AfterExportedRoot(_)
            | FragmentHeapCopyFaultPoint::AfterCandidateValidation
            | FragmentHeapCopyFaultPoint::BeforeFinalMatch
            | FragmentHeapCopyFaultPoint::BeforeSwap => 3,
            _ => unreachable!("the NativeRecord fault cohort is closed"),
        };
        assert_eq!(
            after.initialized_records_dropped - before.initialized_records_dropped,
            expected_record_drops
        );
        failure.owner.close();
    }
}

#[test]
fn native_record_exact_boxes_are_named_failure_atomic_sites() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    for fault in [
        FragmentHeapCopyFaultPoint::BeforeNativeRecordSourceChildrenBox,
        FragmentHeapCopyFaultPoint::BeforeNativeRecordDestinationChildrenBox,
    ] {
        let owner = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young: direct_input_with_capacity(3, 7, DirectStartShape::Boxed),
                old: direct_input_with_capacity(2, 5, DirectStartShape::Cons),
                resident_descriptors: vec![Some(float(1.25))].into_boxed_slice(),
                descriptor_capacity: 4,
            },
        )
        .unwrap();
        let projection = owner_projection_state(&owner);
        let roots = vec![
            owner
                .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
                .unwrap(),
            ExecutionWord::external(ExternalKind::Boxed, 1, 0).unwrap(),
        ]
        .into_boxed_slice();
        let roots_content = roots.clone();
        let roots_ptr = roots.as_ptr();
        let transit = owner
            .prepare_fragment_heap_copy_transit(
                &domain.lease,
                fragments.sealed_native_record_graph(),
            )
            .unwrap();
        let retirements = fragments.fragment_domain.lifecycle_snapshot().retirements;
        let before = test_lifecycle();
        let failure = owner
            .install_fragment_copy_with_fault(&domain.lease, roots, transit, fault)
            .err()
            .expect("each exact-box site rejects before publication");
        assert_eq!(failure.rejection, FragmentHeapCopyRejection::Allocation);
        assert_eq!(owner_projection_state(&failure.owner), projection);
        assert_eq!(failure.existing_roots.as_ptr(), roots_ptr);
        assert_eq!(failure.existing_roots, roots_content);
        assert_eq!(
            fragments.fragment_domain.lifecycle_snapshot().retirements,
            retirements + 1
        );
        let after = test_lifecycle();
        assert_eq!(after.fragment_copy_commits, before.fragment_copy_commits);
        assert_eq!(
            after.allocations - before.allocations,
            after.deallocations - before.deallocations
        );
        let expected_record_drops =
            if fault == FragmentHeapCopyFaultPoint::BeforeNativeRecordDestinationChildrenBox {
                1
            } else {
                0
            };
        assert_eq!(
            after.initialized_records_dropped - before.initialized_records_dropped,
            expected_record_drops
        );
        failure.owner.close();
    }

    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let transit = owner
        .prepare_fragment_heap_copy_transit(&domain.lease, fragments.sealed_native_record_graph())
        .unwrap();
    let success = match owner.install_fragment_copy_with_fault(
        &domain.lease,
        Box::new([]),
        transit,
        FragmentHeapCopyFaultPoint::AfterImportedNativeRecordChild {
            record: 2,
            child: 2,
        },
    ) {
        Ok(success) => success,
        Err(_) => panic!("an empty record has no field child rewrite seam"),
    };
    assert_eq!(success.exported_roots.len(), 4);
    success.owner.close();
}

#[test]
fn fragment_heap_copy_cold_only_import_has_no_start_byte_fault_seam() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: direct_input_with_capacity(3, 5, DirectStartShape::Boxed),
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            descriptor_capacity: 3,
        },
    )
    .unwrap();
    let transit = owner
        .prepare_fragment_heap_copy_transit(&domain.lease, fragments.sealed_identity_roots())
        .unwrap();
    let success = match owner.install_fragment_copy_with_fault(
        &domain.lease,
        Box::new([]),
        transit,
        FragmentHeapCopyFaultPoint::AfterImportedStartByte(1),
    ) {
        Ok(success) => success,
        Err(_) => panic!("a cold-only import has no imported start-byte seam"),
    };
    assert_eq!(success.exported_roots.len(), 3);
    assert_eq!(
        LiveB5Source::open(&success.owner)
            .unwrap()
            .descriptor
            .young_len,
        3
    );
    success.owner.close();
}

#[test]
fn fragment_heap_copy_faults_cover_existing_b5_replacement() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    for point in [
        RelocationFaultPoint::BeforeAllocation,
        RelocationFaultPoint::AfterHeader,
        RelocationFaultPoint::AfterDescriptor,
        RelocationFaultPoint::AfterYoungWord(1),
        RelocationFaultPoint::AfterOldWord(1),
        RelocationFaultPoint::AfterOldStartByte(1),
        RelocationFaultPoint::BeforeRootAllocation,
        RelocationFaultPoint::AfterRootRewrite(1),
        RelocationFaultPoint::BeforeDescriptorAllocation(1),
        RelocationFaultPoint::AfterDescriptorPayloadClone(1),
        RelocationFaultPoint::AfterDescriptorRecord(1),
        RelocationFaultPoint::AfterDescriptorSlot(1),
    ] {
        let owner = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                // Keep the destination full so this exercises replacement,
                // rather than the fitting ordinary Fragment append.
                young: direct_input_with_capacity(3, 3, DirectStartShape::Boxed),
                old: direct_input_with_capacity(2, 5, DirectStartShape::Cons),
                resident_descriptors: vec![Some(float(1.25))].into_boxed_slice(),
                descriptor_capacity: 2,
            },
        )
        .unwrap();
        let identity = owner.owner_identity().unwrap();
        let bytes = owner.requested_bytes().unwrap();
        let projection = owner_projection_state(&owner);
        let root = owner
            .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
            .unwrap();
        let roots = vec![root].into_boxed_slice();
        let roots_ptr = roots.as_ptr();
        let (fragment, probe) = fragments.sealed_tuple(&[66]);
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let retirements = fragments.fragment_domain.lifecycle_snapshot().retirements;
        let physical_before = test_lifecycle();
        let fault = FragmentHeapCopyFaultPoint::Existing(point);
        let failure =
            match owner.install_fragment_copy_with_fault(&domain.lease, roots, transit, fault) {
                Ok(_) => panic!("replacement fault {point:?} must reject"),
                Err(failure) => failure,
            };
        assert_eq!(
            failure.rejection,
            FragmentHeapCopyRejection::Injected(fault)
        );
        assert_eq!(failure.owner.owner_identity().unwrap(), identity);
        assert_eq!(failure.owner.requested_bytes().unwrap(), bytes);
        assert_eq!(owner_projection_state(&failure.owner), projection);
        assert_eq!(failure.existing_roots.as_ptr(), roots_ptr);
        assert_eq!(failure.existing_roots.as_ref(), &[root]);
        assert_eq!(
            fragments.fragment_domain.lifecycle_snapshot().retirements,
            retirements + 1
        );
        assert!(probe.upgrade().is_none());
        let physical_after = test_lifecycle();
        assert_eq!(
            physical_after.fragment_copy_commits,
            physical_before.fragment_copy_commits
        );
        assert_eq!(
            physical_after.allocations - physical_before.allocations,
            physical_after.deallocations - physical_before.deallocations
        );
        drop(failure.owner);
    }
}

#[test]
pub(super) fn fragment_heap_copy_normalizes_large_structural_maps_to_direct_hamt_heads() {
    for source_shape in [FragmentObjectShape::FlatMap, FragmentObjectShape::HamtMap] {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let pairs = (0..40_i64)
            .rev()
            .map(|key| (key, key * 10))
            .collect::<Vec<_>>();
        let (fragment, probe) = match source_shape {
            FragmentObjectShape::FlatMap => fragments.sealed_flat_map(&pairs),
            FragmentObjectShape::HamtMap => fragments.sealed_hamt_map_with_duplicate_roots(&pairs),
            _ => unreachable!("the structural map cohort is exhaustive"),
        };
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let success = match owner.install_fragment_copy(&domain.lease, Box::new([]), transit) {
            Ok(success) => success,
            Err(failure) => panic!(
                "valid structural Fragment map must install: {:?}",
                failure.rejection
            ),
        };
        assert!(probe.upgrade().is_none());
        let expected_root_count = if source_shape == FragmentObjectShape::HamtMap {
            2
        } else {
            1
        };
        assert_eq!(success.exported_roots.len(), expected_root_count);
        let source = LiveB5Source::open(&success.owner).unwrap();
        let growth = B5Growth {
            young_capacity: source.descriptor.young_capacity + 1,
            old_capacity: source.descriptor.old_capacity + 1,
            cold_capacity: source.descriptor.cold_capacity + 1,
        };
        let grown = match success.owner.grow_stopped(success.exported_roots, growth) {
            Ok(grown) => grown,
            Err(_) => panic!("copied structural Fragment map must relocate"),
        };
        let collected = match grown.owner.collect_stopped(grown.roots) {
            Ok(collected) => collected,
            Err(_) => panic!("copied structural Fragment map must collect"),
        };
        if source_shape == FragmentObjectShape::HamtMap {
            assert_eq!(collected.roots[0], collected.roots[1]);
        }
        let DecodedExecutionWord::Direct(reference) = collected.roots[0].decode().unwrap() else {
            panic!("the selected canonical map is a direct resident graph");
        };
        let source = LiveB5Source::open(&collected.owner).unwrap();
        let (space, start, _) = source
            .direct_coordinate(reference, RelocationWordLocation::Root(0))
            .unwrap();
        let view = DirectMapAllocationView::at(&source, space, start)
            .unwrap()
            .expect("the copied map head has a checked direct allocation");
        assert!(matches!(
            view.kind(),
            DirectMapAllocationKind::HamtHead { map_size: 40, .. }
        ));
        assert!(!view.is_private());
        let mut actual = Vec::new();
        collected
            .owner
            .with_owner_term_ref(collected.roots[0], |map| {
                assert_eq!(
                    map.visit_map_entries(|key, value| {
                        actual.push((key.as_small().unwrap(), value.as_small().unwrap()));
                        true
                    })
                    .unwrap(),
                    Some(40)
                );
            })
            .unwrap();
        actual.sort_unstable();
        assert_eq!(
            actual,
            (0..40_i64).map(|key| (key, key * 10)).collect::<Vec<_>>()
        );
        collected.owner.close();
    }
}

#[test]
fn fragment_heap_copy_hashes_nested_raw_hamt_key_through_its_typed_nodes() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let inner = (0..64_i64).map(|key| (key, key + 100)).collect::<Vec<_>>();
    let outer = (100..132_i64)
        .map(|key| (key, key + 200))
        .collect::<Vec<_>>();
    let inner_store = PersistentMapStore::from_hamt_pairs_last_wins(
        domain.vm.clone(),
        inner
            .iter()
            .map(|(key, value)| (persistent_small(*key), persistent_small(*value)))
            .collect(),
    )
    .unwrap();
    let inner_root = PersistentRoot::from_nested_store_edge(
        crate::execution_word::persistent_map_store::PersistentNestedStoreEdge::from_shared(
            Arc::new(inner_store),
        ),
    );
    let expected_inner_hash = PersistentMapStore::new_dynamic(domain.vm.clone())
        .map_update_hash_for_test(&inner_root)
        .unwrap();
    let outer_store = PersistentMapStore::from_hamt_pairs_last_wins(
        domain.vm.clone(),
        outer
            .iter()
            .map(|(key, value)| (persistent_small(*key), persistent_small(*value)))
            .chain([(inner_root, persistent_small(777))])
            .collect(),
    )
    .unwrap();
    let outer_root = PersistentRoot::from_nested_store_edge(
        crate::execution_word::persistent_map_store::PersistentNestedStoreEdge::from_shared(
            Arc::new(outer_store),
        ),
    );
    let expected_hash = PersistentMapStore::new_dynamic(domain.vm.clone())
        .map_update_hash_for_test(&outer_root)
        .unwrap();

    for shape in [FragmentObjectShape::FlatMap, FragmentObjectShape::HamtMap] {
        let (fragment, probe) = fragments.sealed_flat_map_with_map_key(shape, &inner, &outer);
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let success = match owner.install_fragment_copy(&domain.lease, Box::new([]), transit) {
            Ok(success) => success,
            Err(failure) => panic!("nested raw HAMT copy failed: {:?}", failure.rejection),
        };
        assert!(probe.upgrade().is_none());
        let map = success.exported_roots[0];
        let mut nested_hash = None;
        let copied_hash = success
            .owner
            .with_owner_term_ref(map, |term| {
                assert_eq!(
                    term.visit_map_entries(|key, value| {
                        if matches!(key.class().unwrap(), LexicalTermClass::Map { pairs: 64 }) {
                            assert_eq!(value.as_small().unwrap(), 777);
                            nested_hash = Some(key.exact_hash().unwrap());
                        }
                        true
                    })
                    .unwrap(),
                    Some(33)
                );
                term.exact_hash().unwrap()
            })
            .unwrap();
        assert!(
            nested_hash.is_some(),
            "the copied map retains its nested key"
        );
        assert_eq!(nested_hash, Some(expected_inner_hash));
        assert_eq!(copied_hash, expected_hash);
        success.owner.close();
    }
}

#[test]
fn fragment_heap_copy_rebuilds_and_retires_ten_thousand_nested_structural_maps() {
    for (shape, depth) in [
        (FragmentObjectShape::FlatMap, 1),
        (FragmentObjectShape::HamtMap, 1),
        (FragmentObjectShape::FlatMap, 10_000),
        (FragmentObjectShape::HamtMap, 10_000),
    ] {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let (fragment, probe) = fragments.sealed_nested_structural_map_chain(shape, depth);
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let success = match owner.install_fragment_copy(&domain.lease, Box::new([]), transit) {
            Ok(success) => success,
            Err(_) => panic!("nested structural Fragment map chain must copy"),
        };
        assert!(probe.upgrade().is_none());
        assert_eq!(success.exported_roots.len(), 1);
        let root = success.exported_roots[0];
        assert!(matches!(
            root.decode().unwrap(),
            DecodedExecutionWord::Direct(_)
        ));
        let source = LiveB5Source::open(&success.owner).unwrap();
        let DecodedExecutionWord::Direct(reference) = root.decode().unwrap() else {
            unreachable!();
        };
        let (space, start, _) = source
            .direct_coordinate(reference, RelocationWordLocation::Root(0))
            .unwrap();
        let view = DirectMapAllocationView::at(&source, space, start)
            .unwrap()
            .expect("the nested map root is a checked direct allocation");
        assert_eq!(
            view.kind(),
            DirectMapAllocationKind::FlatMap { pair_count: 1 }
        );
        assert!(!view.is_private());

        let descriptor = LiveB5Source::open(&success.owner).unwrap().descriptor;
        let growth = B5Growth {
            young_capacity: descriptor.young_capacity + 1,
            old_capacity: descriptor.old_capacity + 1,
            cold_capacity: descriptor.cold_capacity + 1,
        };
        let grown = success
            .owner
            .grow_stopped(success.exported_roots, growth)
            .ok()
            .expect("nested direct map graph grows");
        let collected = grown
            .owner
            .collect_stopped(grown.roots)
            .ok()
            .expect("nested direct map graph collects");
        let mut current = collected.roots[0];
        for index in 0..depth {
            let next = collected
                .owner
                .with_owner_term_ref(current, |map| {
                    let mut next = None;
                    let count = map
                        .visit_map_entries(|_key, value| {
                            next = Some(value.execution_word());
                            true
                        })
                        .unwrap();
                    assert_eq!(count, Some(1));
                    next.expect("the one-pair map has a value")
                })
                .unwrap();
            if index + 1 == depth {
                assert!(matches!(
                    next.decode().unwrap(),
                    DecodedExecutionWord::Small(91)
                ));
            } else {
                assert!(matches!(
                    next.decode().unwrap(),
                    DecodedExecutionWord::Direct(_)
                ));
                current = next;
            }
        }
        collected.owner.close();
    }
}

#[test]
pub(super) fn fragment_heap_copy_rejects_duplicate_structural_map_keys_before_publication() {
    for shape in [FragmentObjectShape::FlatMap, FragmentObjectShape::HamtMap] {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let projection = owner_projection_state(&owner);
        let (fragment, probe) = match shape {
            FragmentObjectShape::FlatMap => fragments.sealed_flat_map(&[(1, 10), (1, 20)]),
            FragmentObjectShape::HamtMap => fragments.sealed_hamt_map(&[(1, 10), (1, 20)]),
            _ => unreachable!("the structural map cohort is exhaustive"),
        };
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let before = test_lifecycle();
        let failure = owner
            .install_fragment_copy(&domain.lease, Box::new([]), transit)
            .err()
            .expect("duplicate structural Fragment map keys must reject");
        assert_eq!(
            failure.rejection,
            FragmentHeapCopyRejection::MapSemantics(PersistentMapRejection::DuplicateKey)
        );
        assert_eq!(owner_projection_state(&failure.owner), projection);
        assert!(failure.existing_roots.is_empty());
        assert!(probe.upgrade().is_none());
        let after = test_lifecycle();
        assert_eq!(after.fragment_copy_commits, before.fragment_copy_commits);
        assert_eq!(
            after.allocations - before.allocations,
            after.deallocations - before.deallocations
        );
        failure.owner.close();
    }
}

#[test]
fn activated_module_literal_hamt_import_reuses_prebuilt_store_without_replanning() {
    let domain = Domain::new();
    let literal = EtfTerm::Map(
        (0_u8..33)
            .map(|key| {
                (
                    EtfTerm::SmallInteger(key),
                    EtfTerm::Tuple(vec![EtfTerm::SmallInteger(key + 1)]),
                )
            })
            .collect(),
    );
    let cohort = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&literal)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let prepared = prepare_module_literal_batch(&cohort, &[0], &domain.lease);
    let (_roles, shared) = prepared.into_module_literal_batch_parts();
    let mut shared = shared.into_vec();
    assert_eq!(shared.len(), 1);
    let prepared_source = shared.pop().unwrap();
    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let (destination, binding) = owner.begin_fragment_heap_copy(&domain.lease).unwrap();
    let transit = prepared_source.into_import_heap_copy_transit(binding);
    let source = match transit.into_heap_copy_source(&destination) {
        Ok(source) => source,
        Err(_) => panic!("matching module-literal destination must admit"),
    };
    let live = LiveB5Source::open(&owner).unwrap();
    let plan = FragmentCopyPlan::prepare_module_literal(
        &source,
        live.descriptor.young_len,
        live.descriptor.cold_len,
        &FragmentHeapCopyFaultSelector::default(),
    )
    .unwrap();
    let report = plan.planning_report;
    let hamt = report.module_literal_hamt;
    assert_eq!(hamt, ModuleLiteralHamtPlanningReport::default());
    drop(plan);
    assert!(!source.retire_contained());
    owner.close();
}

#[test]
fn fragment_heap_copy_structural_map_semantic_reserve_faults_are_failure_atomic() {
    for shape in [FragmentObjectShape::FlatMap, FragmentObjectShape::HamtMap] {
        let baseline_domain = Domain::new();
        let baseline_fragments = HamtFragmentDomain::new(&baseline_domain.vm);
        let baseline_owner = RegionSetOwner::build_empty(&baseline_domain.lease).unwrap();
        let (baseline_fragment, baseline_probe) = match shape {
            FragmentObjectShape::FlatMap => {
                baseline_fragments.sealed_flat_map(&[(3, 30), (1, 10), (2, 20)])
            }
            FragmentObjectShape::HamtMap => {
                baseline_fragments.sealed_hamt_map(&[(3, 30), (1, 10), (2, 20)])
            }
            _ => unreachable!("the structural map cohort is exhaustive"),
        };
        let baseline_transit = baseline_owner
            .prepare_fragment_heap_copy_transit(&baseline_domain.lease, baseline_fragment)
            .unwrap();
        arm_semantic_reserve_fault(usize::MAX);
        let baseline = match baseline_owner.install_fragment_copy(
            &baseline_domain.lease,
            Box::new([]),
            baseline_transit,
        ) {
            Ok(success) => success,
            Err(failure) => panic!(
                "unarmed Fragment map copy must succeed: {:?}",
                failure.rejection
            ),
        };
        let (armed, reserve_attempts) = clear_semantic_reserve_fault();
        assert!(armed);
        assert!(reserve_attempts > 0);
        assert!(baseline_probe.upgrade().is_none());
        baseline.owner.close();

        for ordinal in 0..reserve_attempts {
            let domain = Domain::new();
            let fragments = HamtFragmentDomain::new(&domain.vm);
            let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
            let projection = owner_projection_state(&owner);
            let (fragment, probe) = match shape {
                FragmentObjectShape::FlatMap => {
                    fragments.sealed_flat_map(&[(3, 30), (1, 10), (2, 20)])
                }
                FragmentObjectShape::HamtMap => {
                    fragments.sealed_hamt_map(&[(3, 30), (1, 10), (2, 20)])
                }
                _ => unreachable!("the structural map cohort is exhaustive"),
            };
            let transit = owner
                .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
                .unwrap();
            let before = test_lifecycle();
            arm_semantic_reserve_fault(ordinal);
            let failure = owner
                .install_fragment_copy(&domain.lease, Box::new([]), transit)
                .err()
                .expect("every observed Fragment map reserve ordinal must reject");
            assert!(matches!(
                failure.rejection,
                FragmentHeapCopyRejection::MapSemantics(PersistentMapRejection::Storage { .. })
            ));
            assert_eq!(owner_projection_state(&failure.owner), projection);
            assert!(failure.existing_roots.is_empty());
            assert!(probe.upgrade().is_none());
            assert!(!clear_semantic_reserve_fault().0);
            let after = test_lifecycle();
            assert_eq!(after.fragment_copy_commits, before.fragment_copy_commits);
            assert_eq!(
                after.allocations - before.allocations,
                after.deallocations - before.deallocations
            );
            failure.owner.close();
        }
    }
}

#[test]
fn fragment_heap_copy_flat_map_magic_values_copy_but_magic_keys_reject() {
    let value_domain = Domain::new();
    let value_fragments = HamtFragmentDomain::new(&value_domain.vm);
    let value_identity = Ref::external(
        erly_symbols::Ref::new(
            Atom::known("fragment-map-magic-value@copy.test"),
            7,
            &[181, 0, 0, 0, 0],
        )
        .unwrap(),
    );
    let expected_value_identity = value_identity.clone();
    let (value_payload, value_saves, value_drops) = tracked_magic_payload(None);
    let value_payload_alias = value_payload.clone();
    let value_owner = RegionSetOwner::build_empty(&value_domain.lease).unwrap();
    let (value_fragment, value_probe) =
        value_fragments.sealed_flat_map_with_magic(value_identity, value_payload, false);
    let value_transit = value_owner
        .prepare_fragment_heap_copy_transit(&value_domain.lease, value_fragment)
        .unwrap();
    let value_success =
        match value_owner.install_fragment_copy(&value_domain.lease, Box::new([]), value_transit) {
            Ok(success) => success,
            Err(_) => panic!("external MagicRef map value must copy"),
        };
    assert!(value_probe.upgrade().is_none());
    let map_root = value_success.exported_roots[0];
    let DecodedExecutionWord::Direct(map_reference) = map_root.decode().unwrap() else {
        panic!("the selected FlatMap family is a direct resident allocation");
    };
    let source = LiveB5Source::open(&value_success.owner).unwrap();
    let (space, start, _) = source
        .direct_coordinate(map_reference, RelocationWordLocation::Root(0))
        .unwrap();
    let view = DirectMapAllocationView::at(&source, space, start)
        .unwrap()
        .expect("the copied map has a checked direct allocation");
    assert_eq!(
        view.kind(),
        DirectMapAllocationKind::FlatMap { pair_count: 1 }
    );
    assert!(!view.is_private());
    let pairs = resident_map_pairs(&value_success.owner, map_root);
    assert_eq!(pairs.len(), 1);
    assert_eq!(pairs[0].0, ExecutionWord::small(1).unwrap());
    let DecodedExecutionWord::External(magic_reference) = pairs[0].1.decode().unwrap() else {
        panic!("external MagicRef map value must remain a descriptor");
    };
    let magic_reference = value_success
        .owner
        .descriptor_reference(NonZeroU32::new(magic_reference.owner_slot()).unwrap())
        .unwrap();
    let ResidentDescriptorView::MagicRef(magic) = value_success
        .owner
        .project_descriptor(magic_reference)
        .unwrap()
    else {
        panic!("map value must select the MagicRef descriptor");
    };
    assert_eq!(magic.identity, expected_value_identity);
    assert!(magic.payload.same_shell(&value_payload_alias));
    assert_eq!(value_saves.load(Ordering::SeqCst), 0);
    value_success.owner.close();
    assert_eq!(value_drops.load(Ordering::SeqCst), 0);
    drop(value_payload_alias);
    assert_eq!(value_drops.load(Ordering::SeqCst), 1);

    let key_domain = Domain::new();
    let key_fragments = HamtFragmentDomain::new(&key_domain.vm);
    let key_identity = Ref::external(
        erly_symbols::Ref::new(
            Atom::known("fragment-map-magic-key@copy.test"),
            7,
            &[191, 0, 0, 0, 0],
        )
        .unwrap(),
    );
    let (key_payload, key_saves, key_drops) = tracked_magic_payload(None);
    let key_payload_alias = key_payload.clone();
    let key_owner = RegionSetOwner::build_empty(&key_domain.lease).unwrap();
    let key_projection = owner_projection_state(&key_owner);
    let (key_fragment, key_probe) =
        key_fragments.sealed_flat_map_with_magic(key_identity, key_payload, true);
    let key_transit = key_owner
        .prepare_fragment_heap_copy_transit(&key_domain.lease, key_fragment)
        .unwrap();
    let before = test_lifecycle();
    let key_failure = key_owner
        .install_fragment_copy(&key_domain.lease, Box::new([]), key_transit)
        .err()
        .expect("external MagicRef map key must reject before publication");
    assert_eq!(
        key_failure.rejection,
        FragmentHeapCopyRejection::MapSemantics(PersistentMapRejection::ExternalIdentityProvenance,)
    );
    assert_eq!(owner_projection_state(&key_failure.owner), key_projection);
    assert!(key_failure.existing_roots.is_empty());
    assert!(key_probe.upgrade().is_none());
    assert_eq!(key_saves.load(Ordering::SeqCst), 0);
    let after = test_lifecycle();
    assert_eq!(after.fragment_copy_commits, before.fragment_copy_commits);
    assert_eq!(
        after.allocations - before.allocations,
        after.deallocations - before.deallocations
    );
    key_failure.owner.close();
    assert_eq!(key_drops.load(Ordering::SeqCst), 0);
    drop(key_payload_alias);
    assert_eq!(key_drops.load(Ordering::SeqCst), 1);
}

#[test]
pub(super) fn fragment_heap_copy_structural_map_faults_are_failure_atomic() {
    for (shape, fault) in [FragmentObjectShape::FlatMap, FragmentObjectShape::HamtMap]
        .into_iter()
        .flat_map(|shape| {
            [
                FragmentHeapCopyFaultPoint::AfterPlanning,
                FragmentHeapCopyFaultPoint::AfterImportedWord(1),
                FragmentHeapCopyFaultPoint::AfterCandidateValidation,
            ]
            .into_iter()
            .map(move |fault| (shape, fault))
        })
    {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let projection = owner_projection_state(&owner);
        let (fragment, probe) = match shape {
            FragmentObjectShape::FlatMap => fragments.sealed_flat_map(&[(2, 20), (1, 10)]),
            FragmentObjectShape::HamtMap => fragments.sealed_hamt_map(&[(2, 20), (1, 10)]),
            _ => unreachable!("the structural map cohort is exhaustive"),
        };
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let before = test_lifecycle();
        let failure = owner
            .install_fragment_copy_with_fault(&domain.lease, Box::new([]), transit, fault)
            .err()
            .expect("every structural map planning or child-import fault must reject");
        assert_eq!(
            failure.rejection,
            FragmentHeapCopyRejection::Injected(fault)
        );
        assert_eq!(owner_projection_state(&failure.owner), projection);
        assert!(failure.existing_roots.is_empty());
        assert!(probe.upgrade().is_none());
        let after = test_lifecycle();
        assert_eq!(after.fragment_copy_commits, before.fragment_copy_commits);
        assert_eq!(
            after.allocations - before.allocations,
            after.deallocations - before.deallocations
        );
        failure.owner.close();
    }
}

#[test]
pub(super) fn fragment_heap_copy_fun_preserves_metadata_aliases_growth_collection_and_retirement() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let before = test_lifecycle();
    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let (fragment, probe) = fragments.sealed_fun_with_aliased_tuple();
    let transit = owner
        .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
        .unwrap();
    let success = owner
        .install_fragment_copy(&domain.lease, Box::new([]), transit)
        .unwrap_or_else(|failure| panic!("Fun copy rejected: {:?}", failure.rejection));
    assert!(probe.upgrade().is_none());
    assert_eq!(success.exported_roots.len(), 2);

    let assert_funs = |owner: &RegionSetOwner, roots: &[ExecutionWord]| {
        let DecodedExecutionWord::External(reference) = roots[0].decode().unwrap() else {
            panic!("a resident Fun exports one descriptor root");
        };
        let reference = owner
            .descriptor_reference(NonZeroU32::new(reference.owner_slot()).unwrap())
            .unwrap();
        let fun = owner.project_fun_descriptor(reference).unwrap();
        assert_eq!(fun.kind, FunKind::Local);
        assert_eq!(fun.module.atom().as_str(), "b5_fragment_fun_module");
        assert_eq!(fun.function.atom().as_str(), "b5_fragment_fun_function");
        assert_eq!(fun.arity, 2);
        assert_eq!(fun.fun_label, 17);
        assert_eq!(fun.index, 3);
        assert_eq!(fun.old_index, -8);
        assert_eq!(fun.old_uniq, 91);
        assert_eq!(
            fun.new_uniq,
            Some(&core::array::from_fn::<_, 16, _>(|index| index as u8))
        );
        let creator = fun.creator.expect("local creator survives materialization");
        assert_eq!((creator.id(), creator.serial()), (0, 0));
        assert_eq!(fun.environment.len(), 2);
        assert_eq!(fun.environment[0], fun.environment[1]);
        assert!(matches!(
            fun.environment[0].decode().unwrap(),
            DecodedExecutionWord::Direct(_)
        ));

        let DecodedExecutionWord::External(reference) = roots[1].decode().unwrap() else {
            panic!("an external resident Fun exports one descriptor root");
        };
        let reference = owner
            .descriptor_reference(NonZeroU32::new(reference.owner_slot()).unwrap())
            .unwrap();
        let fun = owner.project_fun_descriptor(reference).unwrap();
        assert_eq!(fun.kind, FunKind::External);
        assert_eq!(
            fun.module.atom().as_str(),
            "b5_fragment_external_fun_module"
        );
        assert_eq!(
            fun.function.atom().as_str(),
            "b5_fragment_external_fun_function"
        );
        assert_eq!(fun.arity, 300);
        assert_eq!(fun.fun_label, u32::MAX);
        assert_eq!(fun.index, 0);
        assert_eq!(fun.old_index, 0);
        assert_eq!(fun.old_uniq, 0);
        assert_eq!(fun.new_uniq, None);
        assert_eq!(fun.creator, None);
        assert!(fun.environment.is_empty());
    };

    assert_funs(&success.owner, &success.exported_roots);
    let descriptor = owner_projection_state(&success.owner).descriptor;
    let grown = success
        .owner
        .grow_stopped(
            success.exported_roots,
            B5Growth {
                young_capacity: descriptor.young_capacity + 1,
                old_capacity: descriptor.old_capacity + 1,
                cold_capacity: descriptor.cold_capacity + 1,
            },
        )
        .unwrap_or_else(|failure| panic!("Fun growth rejected: {:?}", failure.rejection));
    assert_funs(&grown.owner, &grown.roots);
    let collected = grown
        .owner
        .collect_stopped(grown.roots)
        .unwrap_or_else(|failure| panic!("Fun collection rejected: {:?}", failure.rejection));
    assert_funs(&collected.owner, &collected.roots);
    assert_eq!(collected.report.reachable_descriptors, 2);
    assert_eq!(collected.report.reachable_young_objects, 1);
    let after_copy = test_lifecycle();
    assert_eq!(
        after_copy.fragment_copy_commits,
        before.fragment_copy_commits + 1
    );
    collected.owner.close();
    let after_close = test_lifecycle();
    assert_eq!(
        after_close.allocations - before.allocations,
        after_close.deallocations - before.deallocations
    );
}

#[test]
pub(super) fn fragment_heap_copy_fun_allocation_and_child_faults_are_failure_atomic() {
    for fault in [
        FragmentHeapCopyFaultPoint::BeforeFunSourceChildrenBox,
        FragmentHeapCopyFaultPoint::AfterImportedFunChild { fun: 1, child: 1 },
        FragmentHeapCopyFaultPoint::BeforeFunDestinationChildrenBox,
    ] {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let projection = owner_projection_state(&owner);
        let (fragment, probe) = fragments.sealed_fun_with_aliased_tuple();
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let before = test_lifecycle();
        let failure = owner
            .install_fragment_copy_with_fault(&domain.lease, Box::new([]), transit, fault)
            .err()
            .expect("every Fun planning or child-import fault must reject");
        let expected = match fault {
            FragmentHeapCopyFaultPoint::BeforeFunSourceChildrenBox
            | FragmentHeapCopyFaultPoint::BeforeFunDestinationChildrenBox => {
                FragmentHeapCopyRejection::Allocation
            }
            FragmentHeapCopyFaultPoint::AfterImportedFunChild { .. } => {
                FragmentHeapCopyRejection::Injected(fault)
            }
            _ => unreachable!("the Fun fault cohort is closed"),
        };
        assert_eq!(failure.rejection, expected);
        assert_eq!(owner_projection_state(&failure.owner), projection);
        assert!(failure.existing_roots.is_empty());
        assert!(probe.upgrade().is_none());
        let after = test_lifecycle();
        assert_eq!(after.fragment_copy_commits, before.fragment_copy_commits);
        assert_eq!(
            after.allocations - before.allocations,
            after.deallocations - before.deallocations
        );
        failure.owner.close();
    }
}

#[test]
fn fragment_heap_copy_fun_chain_is_iterative_on_small_stack() {
    std::thread::Builder::new()
        .name("fragment-copy-fun-chain".into())
        // Both depth 1 and depth 10,000 overflow a 128 KiB debug
        // worker. This 256 KiB envelope isolates that fixed frame floor
        // while the paired depths prove traversal stays iterative.
        .stack_size(256 * 1024)
        .spawn(|| {
            for depth in [1, 10_000] {
                let domain = Domain::new();
                let fragments = HamtFragmentDomain::new(&domain.vm);
                let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
                let (fragment, probe) = fragments.sealed_nested_fun_chain(depth);
                let transit = owner
                    .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
                    .unwrap();
                let success = owner
                    .install_fragment_copy(&domain.lease, Box::new([]), transit)
                    .unwrap_or_else(|failure| {
                        panic!("deep Fun copy rejected: {:?}", failure.rejection)
                    });
                assert!(probe.upgrade().is_none());
                let collected = success
                    .owner
                    .collect_stopped(success.exported_roots)
                    .unwrap_or_else(|failure| {
                        panic!("deep Fun collection rejected: {:?}", failure.rejection)
                    });
                assert_eq!(collected.report.reachable_descriptors, depth);
                assert_eq!(collected.report.reachable_young_objects, 0);
                collected.owner.close();
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
pub(super) fn fragment_heap_copy_preserves_aliases_and_numeric_payloads() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let fragment = fragments.sealed_alias_numeric_graph();
    let transit = owner
        .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
        .unwrap();
    let success = match owner.install_fragment_copy(&domain.lease, Box::new([]), transit) {
        Ok(success) => success,
        Err(_) => panic!("closed alias graph must install"),
    };
    assert_eq!(success.exported_roots.len(), 5);
    assert_eq!(success.exported_roots[0], success.exported_roots[1]);
    let source = LiveB5Source::open(&success.owner).unwrap();
    let DecodedExecutionWord::Direct(tuple) = success.exported_roots[0].decode().unwrap() else {
        panic!("tuple must be direct");
    };
    let (space, index, _) = source
        .direct_coordinate(tuple, RelocationWordLocation::Root(0))
        .unwrap();
    let first = source
        .word(space, index + 1)
        .unwrap()
        .decode_execution()
        .unwrap();
    let second = source
        .word(space, index + 2)
        .unwrap()
        .decode_execution()
        .unwrap();
    assert_eq!(first, second);
    assert_eq!(first, success.exported_roots[2]);
    match success.exported_roots[3].decode().unwrap() {
        DecodedExecutionWord::External(reference) => match success
            .owner
            .project_descriptor(
                success
                    .owner
                    .descriptor_reference(NonZeroU32::new(reference.owner_slot()).unwrap())
                    .unwrap(),
            )
            .unwrap()
        {
            ResidentDescriptorView::Float(value) => {
                assert_eq!(value.bits, 0x8000_0000_0000_0000);
            }
            _ => panic!("float must retain its typed descriptor"),
        },
        _ => panic!("float must be cold"),
    }
    match success.exported_roots[4].decode().unwrap() {
        DecodedExecutionWord::External(reference) => match success
            .owner
            .project_descriptor(
                success
                    .owner
                    .descriptor_reference(NonZeroU32::new(reference.owner_slot()).unwrap())
                    .unwrap(),
            )
            .unwrap()
        {
            ResidentDescriptorView::BigInt(value) => {
                assert_eq!(value.sign, ResidentBigIntSign::Negative);
                assert_eq!(value.limbs.as_ref(), &[9, 1]);
            }
            _ => panic!("bignum must retain its typed descriptor"),
        },
        _ => panic!("bignum must be cold"),
    }
    drop(success.owner);
}

#[test]
pub(super) fn fragment_heap_copy_preserves_vm_local_identity_semantics_and_aliases() {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    fn digest(value: &impl Hash) -> u64 {
        let mut hasher = DefaultHasher::new();
        value.hash(&mut hasher);
        hasher.finish()
    }

    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let before = fragments.fragment_domain.lifecycle_snapshot();
    let transit = owner
        .prepare_fragment_heap_copy_transit(&domain.lease, fragments.sealed_local_identity_graph())
        .unwrap();
    let success = match owner.install_fragment_copy(&domain.lease, Box::new([]), transit) {
        Ok(success) => success,
        Err(_) => panic!("the closed VM-local identity graph must install"),
    };
    assert_eq!(success.exported_roots.len(), 6);
    assert_eq!(success.exported_roots[0], success.exported_roots[1]);
    assert_ne!(success.exported_roots[0], success.exported_roots[3]);

    let source = LiveB5Source::open(&success.owner).unwrap();
    assert_eq!(source.descriptor.cold_len, 3);
    let DecodedExecutionWord::Direct(tuple) = success.exported_roots[0].decode().unwrap() else {
        panic!("the first-segment tuple must remain direct");
    };
    let (space, tuple_index, _) = source
        .direct_coordinate(tuple, RelocationWordLocation::Root(0))
        .unwrap();
    let tuple_fields = (1..=5)
        .map(|offset| {
            source
                .word(space, tuple_index + offset)
                .unwrap()
                .decode_execution()
                .unwrap()
        })
        .collect::<Vec<_>>();
    assert_eq!(tuple_fields[0], tuple_fields[1]);
    assert_eq!(tuple_fields[0], success.exported_roots[2]);
    assert_eq!(tuple_fields[2], success.exported_roots[3]);
    assert_eq!(tuple_fields[3], success.exported_roots[4]);
    assert_eq!(tuple_fields[4], success.exported_roots[5]);

    for (index, expected_kind) in [
        DescriptorRecordKind::ResidentRef,
        DescriptorRecordKind::ResidentPort,
        DescriptorRecordKind::ResidentPid,
    ]
    .into_iter()
    .enumerate()
    {
        let slot = NonZeroU32::new(u32::try_from(index + 1).unwrap()).unwrap();
        let reference = success.owner.descriptor_reference(slot).unwrap();
        assert_eq!(reference.generation, DescriptorSlotGeneration::INITIAL);
        assert_eq!(reference.kind, expected_kind);
        let DecodedExecutionWord::External(exported) =
            success.exported_roots[index + 2].decode().unwrap()
        else {
            panic!("each VM-local identity must be a cold descriptor");
        };
        assert_eq!(exported.owner_slot(), slot.get());
        assert_eq!(exported.word_offset(), 0);
    }

    let reference = match success
        .owner
        .project_descriptor(
            success
                .owner
                .descriptor_reference(NonZeroU32::new(1).unwrap())
                .unwrap(),
        )
        .unwrap()
    {
        ResidentDescriptorView::Ref(value) => value.identity.clone(),
        _ => panic!("slot one must retain the reference"),
    };
    let port = match success
        .owner
        .project_descriptor(
            success
                .owner
                .descriptor_reference(NonZeroU32::new(2).unwrap())
                .unwrap(),
        )
        .unwrap()
    {
        ResidentDescriptorView::Port(value) => value.identity.clone(),
        _ => panic!("slot two must retain the port"),
    };
    let pid = match success
        .owner
        .project_descriptor(
            success
                .owner
                .descriptor_reference(NonZeroU32::new(3).unwrap())
                .unwrap(),
        )
        .unwrap()
    {
        ResidentDescriptorView::Pid(value) => value.identity.clone(),
        _ => panic!("slot three must retain the pid"),
    };
    let expected_reference = Ref::from_internal(
        domain.vm.clone(),
        &[(1 << 18) - 1, (1 << 16) | (1 << 17), u32::MAX, 0x43, 0],
    );
    let expected_port = domain.vm.mint_port((1 << 60) - 1).unwrap();
    let expected_pid = domain.vm.mint_pid((1 << 28) - 1, u32::MAX).unwrap();
    assert_eq!(reference, expected_reference);
    assert_eq!(
        reference.cmp(&expected_reference),
        core::cmp::Ordering::Equal
    );
    assert_eq!(digest(&reference), digest(&expected_reference));
    assert_eq!(reference.to_string(), expected_reference.to_string());
    assert_eq!(port, expected_port);
    assert_eq!(port.cmp(&expected_port), core::cmp::Ordering::Equal);
    assert_eq!(digest(&port), digest(&expected_port));
    assert_eq!(port.to_string(), expected_port.to_string());
    assert_eq!(pid, expected_pid);
    assert_eq!(pid.cmp(&expected_pid), core::cmp::Ordering::Equal);
    assert_eq!(digest(&pid), digest(&expected_pid));
    assert_eq!(pid.to_string(), expected_pid.to_string());

    let old_reference_display = reference.to_string();
    let old_port_display = port.to_string();
    let old_pid_display = pid.to_string();
    let token = domain.vm.begin_distribution_incarnation().unwrap();
    let node = NodeName::parse("fragment-copy@identity.test").unwrap();
    let mut reservation = NodeIdentityReservation::select(node.clone(), 37);
    let activated = reservation.wire_identity();
    domain
        .vm
        .activate_distribution(&token, &mut reservation)
        .unwrap();
    for (node_atom, creation) in [
        (reference.node_atom(), reference.creation()),
        (port.node_atom(), port.creation()),
        (pid.node_atom(), pid.creation()),
    ] {
        assert_eq!(node_atom, activated.atom().clone());
        assert_eq!(creation, activated.creation());
    }
    assert_ne!(reference.to_string(), old_reference_display);
    assert_ne!(port.to_string(), old_port_display);
    assert_ne!(pid.to_string(), old_pid_display);
    assert_eq!(
        fragments.fragment_domain.lifecycle_snapshot().retirements,
        before.retirements + 1
    );
    success.owner.close();
}

#[test]
pub(super) fn fragment_heap_copy_external_identities_alias_relocate_collect_and_release_one_incarnation()
 {
    fn descriptor<'owner>(
        owner: &'owner RegionSetOwner,
        root: ExecutionWord,
    ) -> ResidentDescriptorView<'owner> {
        let DecodedExecutionWord::External(reference) = root.decode().unwrap() else {
            panic!("an ordinary External identity must remain cold");
        };
        owner
            .project_descriptor(
                owner
                    .descriptor_reference(NonZeroU32::new(reference.owner_slot()).unwrap())
                    .unwrap(),
            )
            .unwrap()
    }

    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let (fragment, fragment_probe, lease, node, creation) =
        fragments.sealed_external_identity_graph();
    let transit = owner
        .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
        .unwrap();
    let success = owner
        .install_fragment_copy(&domain.lease, Box::new([]), transit)
        .ok()
        .expect("the exact ordinary External identity graph installs");
    assert!(fragment_probe.upgrade().is_none());
    assert_eq!(success.exported_roots.len(), 5);
    assert_eq!(success.exported_roots[0], success.exported_roots[1]);

    match descriptor(&success.owner, success.exported_roots[2]) {
        ResidentDescriptorView::Ref(value) => {
            assert_eq!(value.identity.node_atom().as_str(), node.as_str());
            assert_eq!(value.identity.creation(), creation);
            assert_eq!(value.identity.ids(), [59, 61, 67]);
        }
        _ => panic!("the reference must retain its exact descriptor"),
    }
    match descriptor(&success.owner, success.exported_roots[3]) {
        ResidentDescriptorView::Port(value) => {
            assert_eq!(value.identity.node_atom().as_str(), node.as_str());
            assert_eq!(value.identity.creation(), creation);
            assert_eq!(value.identity.id(), 71);
        }
        _ => panic!("the port must retain its exact descriptor"),
    }
    match descriptor(&success.owner, success.exported_roots[4]) {
        ResidentDescriptorView::Pid(value) => {
            assert_eq!(value.identity.node_atom().as_str(), node.as_str());
            assert_eq!(value.identity.creation(), creation);
            assert_eq!((value.identity.id(), value.identity.serial()), (73, 79));
        }
        _ => panic!("the pid must retain its exact descriptor"),
    }

    let source = LiveB5Source::open(&success.owner).unwrap();
    assert_eq!(source.descriptor.cold_len, 3);
    let DecodedExecutionWord::Direct(tuple) = success.exported_roots[0].decode().unwrap() else {
        panic!("the aliasing parent tuple must remain direct");
    };
    let (space, tuple_index, _) = source
        .direct_coordinate(tuple, RelocationWordLocation::Root(0))
        .unwrap();
    assert_eq!(
        source
            .word(space, tuple_index + 1)
            .unwrap()
            .decode_execution()
            .unwrap(),
        success.exported_roots[2]
    );
    assert_eq!(
        source
            .word(space, tuple_index + 2)
            .unwrap()
            .decode_execution()
            .unwrap(),
        success.exported_roots[2]
    );
    let growth = B5Growth {
        young_capacity: source.descriptor.young_capacity + 2,
        old_capacity: source.descriptor.old_capacity + 2,
        cold_capacity: source.descriptor.cold_capacity + 2,
    };
    let grown = success
        .owner
        .grow_stopped(success.exported_roots, growth)
        .ok()
        .expect("ordinary External identity descriptors relocate");
    assert_eq!(grown.roots[0], grown.roots[1]);
    let collected = grown
        .owner
        .collect_stopped(grown.roots)
        .ok()
        .expect("ordinary External identity descriptors collect");
    assert_eq!(collected.roots[0], collected.roots[1]);
    assert_eq!(
        LiveB5Source::open(&collected.owner)
            .unwrap()
            .descriptor
            .cold_len,
        3
    );

    drop(lease);
    assert!(NodeIdentityReservation::exact(node.clone(), creation).is_err());
    collected.owner.close();
    assert!(NodeIdentityReservation::exact(node, creation).is_ok());

    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let destination_before = owner_projection_state(&owner);
    let (fragment, fragment_probe, lease, node, creation) =
        fragments.sealed_external_identity_graph();
    let transit = owner
        .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
        .unwrap();
    let failure = owner
        .install_fragment_copy_with_fault(
            &domain.lease,
            Box::new([]),
            transit,
            FragmentHeapCopyFaultPoint::BeforeSwap,
        )
        .err()
        .expect("the late injected fault rejects before publication");
    assert_eq!(
        failure.rejection,
        FragmentHeapCopyRejection::Injected(FragmentHeapCopyFaultPoint::BeforeSwap)
    );
    assert_eq!(owner_projection_state(&failure.owner), destination_before);
    assert!(fragment_probe.upgrade().is_none());
    drop(lease);
    assert!(NodeIdentityReservation::exact(node.clone(), creation).is_ok());
    failure.owner.close();
}

#[test]
pub(super) fn fragment_heap_copy_preserves_native_record_metadata_values_and_aliases() {
    fn descriptor(owner: &RegionSetOwner, root: ExecutionWord) -> &ResidentNativeRecordDescriptor {
        let DecodedExecutionWord::External(reference) = root.decode().unwrap() else {
            panic!("a copied NativeRecord must remain cold");
        };
        match owner
            .project_descriptor(
                owner
                    .descriptor_reference(NonZeroU32::new(reference.owner_slot()).unwrap())
                    .unwrap(),
            )
            .unwrap()
        {
            ResidentDescriptorView::NativeRecord(record) => record,
            _ => panic!("the copied NativeRecord must retain its descriptor kind"),
        }
    }

    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let transit = owner
        .prepare_fragment_heap_copy_transit(&domain.lease, fragments.sealed_native_record_graph())
        .unwrap();
    let success = match owner.install_fragment_copy(&domain.lease, Box::new([]), transit) {
        Ok(success) => success,
        Err(_) => panic!("the closed NativeRecord graph must install"),
    };
    assert_eq!(success.exported_roots.len(), 4);
    assert_eq!(success.exported_roots[0], success.exported_roots[1]);
    let field_low = crate::atom_registry::intern("fragment_record_field_low").index();
    let field_high = crate::atom_registry::intern("fragment_record_field_high").index();
    let record = descriptor(&success.owner, success.exported_roots[0]);
    with_native_record_definition(&success.owner, record, |definition| {
        assert_eq!(
            definition.module().atom().as_str(),
            "fragment_record_module"
        );
        assert_eq!(definition.name().atom().as_str(), "fragment_record_name");
        assert!(definition.is_exported());
        assert_eq!(
            (0..record.field_count())
                .map(|index| definition.field_name(index).unwrap().index())
                .collect::<Vec<_>>(),
            [field_high, field_low, field_high]
        );
        assert_eq!(record.children.slots.len(), 4);
        assert_eq!(
            record.values()[definition.value_index(0).unwrap()],
            success.exported_roots[3]
        );
        assert_eq!(
            record.values()[definition.value_index(1).unwrap()],
            ExecutionWord::small(42).unwrap()
        );
        assert_eq!(
            record.values()[definition.value_index(2).unwrap()],
            success.exported_roots[3]
        );
    });
    let empty = descriptor(&success.owner, success.exported_roots[2]);
    with_native_record_definition(&success.owner, empty, |definition| {
        assert!(!definition.is_exported());
        assert_eq!(empty.field_count(), 0);
        assert_eq!(empty.children.slots.len(), 1);
    });

    let source = LiveB5Source::open(&success.owner).unwrap();
    assert_eq!(source.descriptor.cold_len, 2);
    let mut sizes = (0..source.descriptor.cold_len)
        .map(|index| {
            source
                .record_pointer(index)
                .unwrap()
                .2
                .ordinary_heap_words()
                .unwrap()
        })
        .collect::<Vec<_>>();
    sizes.sort_unstable();
    assert_eq!(
        sizes,
        [2, 5],
        "record definition is included in the two-word header"
    );
    assert_heap_stock_matches_census(&success.owner);
    let growth = B5Growth {
        young_capacity: source.descriptor.young_capacity + 2,
        old_capacity: source.descriptor.old_capacity + 2,
        cold_capacity: source.descriptor.cold_capacity + 2,
    };
    let grown = match success.owner.grow_stopped(success.exported_roots, growth) {
        Ok(grown) => grown,
        Err(_) => panic!("the copied NativeRecord graph must relocate"),
    };
    let collected = match grown.owner.collect_stopped(grown.roots) {
        Ok(collected) => collected,
        Err(_) => panic!("the copied NativeRecord graph must collect"),
    };
    assert_heap_stock_matches_census(&collected.owner);
    let record = descriptor(&collected.owner, collected.roots[0]);
    with_native_record_definition(&collected.owner, record, |definition| {
        assert_eq!(
            record.values()[definition.value_index(0).unwrap()],
            collected.roots[3]
        );
        assert_eq!(
            record.values()[definition.value_index(2).unwrap()],
            collected.roots[3]
        );
        assert_eq!(
            (0..record.field_count())
                .map(|index| definition.field_name(index).unwrap().index())
                .collect::<Vec<_>>(),
            [field_high, field_low, field_high]
        );
    });
    collected.owner.close();
}

#[test]
fn fragment_heap_copy_plans_deep_native_record_chains_iteratively() {
    const DEPTH: usize = 1_024;

    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let transit = owner
        .prepare_fragment_heap_copy_transit(
            &domain.lease,
            fragments.sealed_native_record_chain(DEPTH),
        )
        .unwrap();
    let success = match owner.install_fragment_copy(&domain.lease, Box::new([]), transit) {
        Ok(success) => success,
        Err(_) => panic!("the deep NativeRecord chain must install iteratively"),
    };
    assert_eq!(success.exported_roots.len(), 1);
    assert_eq!(
        LiveB5Source::open(&success.owner)
            .unwrap()
            .descriptor
            .cold_len,
        DEPTH
    );
    let collected = match success.owner.collect_stopped(success.exported_roots) {
        Ok(collected) => collected,
        Err(_) => panic!("the deep NativeRecord chain must collect iteratively"),
    };
    let source = LiveB5Source::open(&collected.owner).unwrap();
    assert_eq!(source.descriptor.cold_len, DEPTH);
    let mut word = collected.roots[0];
    for index in 0..DEPTH {
        let DecodedExecutionWord::External(reference) = word.decode().unwrap() else {
            panic!("NativeRecord chain entry {index} must remain cold");
        };
        let descriptor = match collected
            .owner
            .project_descriptor(
                collected
                    .owner
                    .descriptor_reference(NonZeroU32::new(reference.owner_slot()).unwrap())
                    .unwrap(),
            )
            .unwrap()
        {
            ResidentDescriptorView::NativeRecord(descriptor) => descriptor,
            _ => panic!("NativeRecord chain entry {index} changed kind"),
        };
        assert_eq!(descriptor.children.slots.len(), 2);
        word = descriptor.values()[0];
    }
    assert_eq!(word, ExecutionWord::nil());
    collected.owner.close();
}

#[test]
pub(super) fn native_record_copy_binding_rejection_and_receiver_loss_retire_source() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let source_owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let destination_owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let destination_before = owner_projection_state(&destination_owner);
    let roots = vec![ExecutionWord::small(71).unwrap()].into_boxed_slice();
    let roots_content = roots.clone();
    let roots_ptr = roots.as_ptr();
    let transit = source_owner
        .prepare_fragment_heap_copy_transit(&domain.lease, fragments.sealed_native_record_graph())
        .unwrap();
    let retirements = fragments.fragment_domain.lifecycle_snapshot().retirements;
    let failure = destination_owner
        .install_fragment_copy(&domain.lease, roots, transit)
        .err()
        .expect("a sibling owner generation cannot admit the record source");
    assert_eq!(
        failure.rejection,
        FragmentHeapCopyRejection::Admission(FragmentHeapCopyAdmissionRejection::Binding(
            FragmentHeapCopyBindingRejection::OwnerGenerationMismatch,
        ))
    );
    assert_eq!(owner_projection_state(&failure.owner), destination_before);
    assert_eq!(failure.existing_roots.as_ptr(), roots_ptr);
    assert_eq!(failure.existing_roots, roots_content);
    assert_eq!(
        fragments.fragment_domain.lifecycle_snapshot().retirements,
        retirements + 1
    );
    source_owner.close();
    failure.owner.close();

    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let owner_before = owner_projection_state(&owner);
    let transit = owner
        .prepare_fragment_heap_copy_transit(&domain.lease, fragments.sealed_native_record_graph())
        .unwrap();
    let retirements = fragments.fragment_domain.lifecycle_snapshot().retirements;
    std::thread::scope(|scope| {
        scope
            .spawn(move || drop(transit))
            .join()
            .expect("receiver loss contains NativeRecord source retirement");
    });
    assert_eq!(
        fragments.fragment_domain.lifecycle_snapshot().retirements,
        retirements + 1
    );
    assert_eq!(owner_projection_state(&owner), owner_before);
    owner.close();
}

#[test]
pub(super) fn fragment_heap_copy_preserves_exact_reference_shells_through_relocation() {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    fn digest(value: &Ref) -> u64 {
        let mut hasher = DefaultHasher::new();
        value.hash(&mut hasher);
        hasher.finish()
    }

    fn projected_ref(owner: &RegionSetOwner, root: ExecutionWord) -> Ref {
        let DecodedExecutionWord::External(reference) = root.decode().unwrap() else {
            panic!("a copied reference must remain cold");
        };
        match owner
            .project_descriptor(
                owner
                    .descriptor_reference(NonZeroU32::new(reference.owner_slot()).unwrap())
                    .unwrap(),
            )
            .unwrap()
        {
            ResidentDescriptorView::Ref(value) => value.identity.clone(),
            _ => panic!("the copied reference must retain its descriptor kind"),
        }
    }

    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let transit = owner
        .prepare_fragment_heap_copy_transit(&domain.lease, fragments.sealed_reference_shape_graph())
        .unwrap();
    let success = match owner.install_fragment_copy(&domain.lease, Box::new([]), transit) {
        Ok(success) => success,
        Err(_) => panic!("the closed reference-shape graph must install"),
    };
    let short = projected_ref(&success.owner, success.exported_roots[1]);
    let wide = projected_ref(&success.owner, success.exported_roots[2]);
    let pid = projected_ref(&success.owner, success.exported_roots[3]);
    let pid_magic = projected_ref(&success.owner, success.exported_roots[4]);
    let pid_fallback = projected_ref(&success.owner, success.exported_roots[5]);
    let magic_fallback = projected_ref(&success.owner, success.exported_roots[6]);
    let both_fallback = projected_ref(&success.owner, success.exported_roots[7]);
    assert_eq!(short.local_parts(&domain.vm), Some(&[11][..]));
    assert_eq!(wide.local_parts(&domain.vm), Some(&[11, 0, 0, 0, 0][..]));
    assert_eq!(short, wide);
    assert_eq!(digest(&short), digest(&wide));
    assert_eq!(
        pid.local_parts(&domain.vm),
        Some(&[1, 1 << 16, 3, 0x43, 0][..])
    );
    assert_eq!(
        pid_magic.local_parts(&domain.vm),
        Some(&[1, (1 << 16) | (1 << 17), 3, 0x43, 0][..])
    );
    assert_eq!(
        pid_fallback.local_parts(&domain.vm),
        Some(&[7, 1 << 16, 3][..])
    );
    assert_eq!(
        magic_fallback.local_parts(&domain.vm),
        Some(&[7, 1 << 17, 3][..])
    );
    assert_eq!(
        both_fallback.local_parts(&domain.vm),
        Some(&[7, (1 << 16) | (1 << 17), 3][..])
    );

    let source = LiveB5Source::open(&success.owner).unwrap();
    let growth = B5Growth {
        young_capacity: source.descriptor.young_capacity + 4,
        old_capacity: source.descriptor.old_capacity + 2,
        cold_capacity: source.descriptor.cold_capacity + 2,
    };
    let grown = match success.owner.grow_stopped(success.exported_roots, growth) {
        Ok(grown) => grown,
        Err(_) => panic!("the copied references must remain relocatable"),
    };
    let collected = match grown.owner.collect_stopped(grown.roots) {
        Ok(collected) => collected,
        Err(_) => panic!("the copied references must remain collectible"),
    };
    let short = projected_ref(&collected.owner, collected.roots[1]);
    let wide = projected_ref(&collected.owner, collected.roots[2]);
    let pid = projected_ref(&collected.owner, collected.roots[3]);
    let pid_magic = projected_ref(&collected.owner, collected.roots[4]);
    let pid_fallback = projected_ref(&collected.owner, collected.roots[5]);
    let magic_fallback = projected_ref(&collected.owner, collected.roots[6]);
    let both_fallback = projected_ref(&collected.owner, collected.roots[7]);
    assert_eq!(short.local_parts(&domain.vm), Some(&[11][..]));
    assert_eq!(wide.local_parts(&domain.vm), Some(&[11, 0, 0, 0, 0][..]));
    assert_eq!(short, wide);
    assert_eq!(digest(&short), digest(&wide));
    assert_eq!(
        pid.local_parts(&domain.vm),
        Some(&[1, 1 << 16, 3, 0x43, 0][..])
    );
    assert_eq!(
        pid_magic.local_parts(&domain.vm),
        Some(&[1, (1 << 16) | (1 << 17), 3, 0x43, 0][..])
    );
    assert_eq!(
        pid_fallback.local_parts(&domain.vm),
        Some(&[7, 1 << 16, 3][..])
    );
    assert_eq!(
        magic_fallback.local_parts(&domain.vm),
        Some(&[7, 1 << 17, 3][..])
    );
    assert_eq!(
        both_fallback.local_parts(&domain.vm),
        Some(&[7, (1 << 16) | (1 << 17), 3][..])
    );
    collected.owner.close();
}

#[test]
pub(super) fn fragment_heap_copy_uses_full_segment_and_offset_loci() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let transit = owner
        .prepare_fragment_heap_copy_transit(
            &domain.lease,
            fragments.sealed_two_segment_alias_graph(),
        )
        .unwrap();
    let success = match owner.install_fragment_copy(&domain.lease, Box::new([]), transit) {
        Ok(success) => success,
        Err(_) => panic!("the two-segment graph must install"),
    };
    assert_eq!(success.exported_roots.len(), 3);
    assert_eq!(success.exported_roots[0], success.exported_roots[1]);
    let source = LiveB5Source::open(&success.owner).unwrap();
    let DecodedExecutionWord::Direct(tuple) = success.exported_roots[0].decode().unwrap() else {
        panic!("the first-segment tuple must remain direct");
    };
    let (space, tuple_index, _) = source
        .direct_coordinate(tuple, RelocationWordLocation::Root(0))
        .unwrap();
    let first_alias = source
        .word(space, tuple_index + 1)
        .unwrap()
        .decode_execution()
        .unwrap();
    let second_alias = source
        .word(space, tuple_index + 2)
        .unwrap()
        .decode_execution()
        .unwrap();
    let nested_bigint = source
        .word(space, tuple_index + 3)
        .unwrap()
        .decode_execution()
        .unwrap();
    assert_eq!(first_alias, second_alias);
    assert_eq!(first_alias, success.exported_roots[2]);
    assert_ne!(nested_bigint, success.exported_roots[0]);
    let DecodedExecutionWord::External(reference) = nested_bigint.decode().unwrap() else {
        panic!("the same-offset second-segment bignum must remain cold");
    };
    match success
        .owner
        .project_descriptor(
            success
                .owner
                .descriptor_reference(NonZeroU32::new(reference.owner_slot()).unwrap())
                .unwrap(),
        )
        .unwrap()
    {
        ResidentDescriptorView::BigInt(value) => {
            assert_eq!(value.sign, ResidentBigIntSign::Positive);
            assert_eq!(value.limbs.as_ref(), &[17, 3]);
        }
        _ => panic!("the nested second-segment value must be a bignum"),
    }
    drop(success.owner);
}

#[test]
fn fragment_heap_copy_plans_deep_chains_without_native_recursion() {
    const DEPTH: usize = 1_024;

    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let transit = owner
        .prepare_fragment_heap_copy_transit(&domain.lease, fragments.sealed_deep_cons_chain(DEPTH))
        .unwrap();
    let success = match owner.install_fragment_copy(&domain.lease, Box::new([]), transit) {
        Ok(success) => success,
        Err(_) => panic!("the deep cons graph must install"),
    };
    let source = LiveB5Source::open(&success.owner).unwrap();
    let mut current = success.exported_roots[0];
    for expected in 0..DEPTH {
        let DecodedExecutionWord::Direct(reference) = current.decode().unwrap() else {
            panic!("each chain locus before the tail must be a cons");
        };
        let (space, index, kind) = source
            .direct_coordinate(reference, RelocationWordLocation::Root(0))
            .unwrap();
        assert_eq!(kind, DirectKind::Cons);
        assert_eq!(
            source
                .word(space, index)
                .unwrap()
                .decode_execution()
                .unwrap(),
            ExecutionWord::small(expected as i64).unwrap()
        );
        current = source
            .word(space, index + 1)
            .unwrap()
            .decode_execution()
            .unwrap();
    }
    assert_eq!(current, ExecutionWord::nil());
    success.owner.close();
}

#[test]
fn fragment_heap_copy_uses_roots_beyond_compact_segment_envelope() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let transit = owner
        .prepare_fragment_heap_copy_transit(
            &domain.lease,
            fragments.sealed_roots_beyond_compact_segment_envelope(),
        )
        .unwrap();
    let success = match owner.install_fragment_copy(&domain.lease, Box::new([]), transit) {
        Ok(success) => success,
        Err(_) => panic!("roots outside the compact 5c envelope must install in 5b"),
    };
    assert_eq!(success.exported_roots.len(), 514);
    assert_eq!(success.exported_roots[0], success.exported_roots[1]);
    assert!(
        success
            .exported_roots
            .iter()
            .all(|root| { matches!(root.decode().unwrap(), DecodedExecutionWord::EmptyTuple) })
    );
    assert_eq!(success.owner.young_word_len(), 0);
    success.owner.close();
}

#[test]
fn fragment_heap_copy_capacity_miss_reserves_fitting_direct_tail() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let (fragment, _) = fragments.sealed_tuple(&[77]);
    let transit = owner
        .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
        .unwrap();
    let first = match owner.install_fragment_copy(&domain.lease, Box::new([]), transit) {
        Ok(success) => success,
        Err(_) => panic!("the first tuple must install"),
    };
    let source = LiveB5Source::open(&first.owner).unwrap();
    let base = super::b5_families::physical_identity(&first.owner);
    assert!(source.descriptor.young_capacity > source.descriptor.young_len);
    let (fragment, _) = fragments.sealed_tuple(&[88]);
    let transit = first
        .owner
        .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
        .unwrap();
    let retained = first.exported_roots[0];
    let second =
        match first
            .owner
            .install_fragment_copy(&domain.lease, first.exported_roots, transit)
        {
            Ok(success) => success,
            Err(_) => panic!("the second tuple must fit the reserved tail"),
        };
    assert_eq!(super::b5_families::physical_identity(&second.owner), base);
    assert_eq!(second.existing_roots[0], retained);
    second.owner.close();
}

#[test]
fn ordinary_owned_inbox_pid_ref_fit_preserves_identity_and_aliases() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: direct_input(2, DirectStartShape::Cons),
            old: direct_input(0, DirectStartShape::Cons),
            resident_descriptors: Box::new([]),
            descriptor_capacity: 0,
        },
    )
    .unwrap();
    let retained = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Cons)
        .unwrap();
    let grown = owner
        .grow_stopped(
            vec![retained].into_boxed_slice(),
            B5Growth {
                young_capacity: 64,
                old_capacity: 0,
                cold_capacity: 8,
            },
        )
        .unwrap_or_else(|_| panic!("the original receiver reserves a typed tail"));
    let mut owner = grown.owner;
    let identity = owner.owner_identity().unwrap();
    let bytes = owner.requested_bytes().unwrap();
    let retained = grown.roots[0];
    let base = RegionSetFragmentInstallVHeapBase {
        young_binary_words: 31,
        old_binary_words: 37,
    };
    let mut owned = Some(
        fragments
            .sealed_pid_ref_graph()
            .into_owned_roots()
            .unwrap()
            .into_terms()
            .collect::<Vec<_>>(),
    );
    let original_seat = owned.as_ref().unwrap().as_ptr();
    let before = owner_projection_state(&owner);
    let refusal = owner
        .try_install_same_vm_owned_term_import_batch_inner(
            &domain.lease,
            &mut owned,
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            base,
            OwnedTermImportBatchFaultSelector::selected(OwnedTermImportBatchFaultPoint::Copy(
                FragmentHeapCopyFaultPoint::AfterImportedRecord(1),
            )),
        )
        .unwrap()
        .unwrap_err();
    assert_eq!(
        refusal.rejection,
        RegionSetFragmentInstallRejection::PreparationPanicked
    );
    assert_eq!(owned.as_ref().unwrap().as_ptr(), original_seat);
    assert_eq!(owner_projection_state(&owner), before);
    let commit = owner
        .try_install_same_vm_owned_term_import_batch(
            &domain.lease,
            &mut owned,
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            base,
        )
        .unwrap()
        .unwrap()
        .expect("the original PID and ref records fit");
    assert!(owned.is_none());
    assert_eq!(
        commit.report.replacement_young_binary_words,
        base.young_binary_words
    );
    assert_eq!(
        commit.report.replacement_old_binary_words,
        base.old_binary_words
    );
    let exported = &commit.exported_roots;
    assert_eq!(owner.owner_identity().unwrap(), identity);
    assert_eq!(owner.requested_bytes().unwrap(), bytes);
    assert_eq!(grown.roots.as_ref(), &[retained]);
    assert!(commit.rewritten_existing_roots.is_none());
    let scan_identity = owner.root_scan_identity(&domain.lease).unwrap();
    owner
        .shallow_validate_root_word(&scan_identity, retained)
        .unwrap();
    let source = LiveB5Source::open(&owner).unwrap();
    for graph in exported.chunks_exact(5) {
        assert_eq!(graph[0], graph[1]);
        let DecodedExecutionWord::Direct(tuple) = graph[0].decode().unwrap() else {
            panic!("the imported tuple stays direct");
        };
        let (space, index, _) = source
            .direct_coordinate(tuple, RelocationWordLocation::Root(0))
            .unwrap();
        assert_eq!(
            source
                .word(space, index + 1)
                .unwrap()
                .decode_execution()
                .unwrap(),
            graph[2]
        );
        assert_eq!(
            source
                .word(space, index + 2)
                .unwrap()
                .decode_execution()
                .unwrap(),
            graph[3]
        );
        assert_eq!(
            source
                .word(space, index + 3)
                .unwrap()
                .decode_execution()
                .unwrap(),
            graph[2]
        );
        let DecodedExecutionWord::External(pid) = graph[2].decode().unwrap() else {
            panic!("the imported PID retains its qualified descriptor");
        };
        assert_eq!(
            owner
                .descriptor_reference(NonZeroU32::new(pid.owner_slot()).unwrap())
                .unwrap()
                .kind,
            DescriptorRecordKind::ResidentPid,
        );
        let DecodedExecutionWord::External(reference) = graph[3].decode().unwrap() else {
            panic!("the imported ref retains its qualified descriptor");
        };
        let descriptor = owner
            .descriptor_reference(NonZeroU32::new(reference.owner_slot()).unwrap())
            .unwrap();
        match owner.project_descriptor(descriptor).unwrap() {
            ResidentDescriptorView::Ref(value) => {
                assert_eq!(value.identity.local_parts(&domain.vm), Some(&[23][..]));
            }
            _ => panic!("the imported ref keeps its original identity"),
        }
    }
    trace_b5_reachability(&source, exported).unwrap();
    owner.close();
}

#[test]
fn fragment_heap_copy_pid_ref_fits_preserve_owner_roots_and_aliases() {
    for batch in [false, true] {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young: direct_input(2, DirectStartShape::Cons),
                old: direct_input(0, DirectStartShape::Cons),
                resident_descriptors: Box::new([]),
                descriptor_capacity: 0,
            },
        )
        .unwrap();
        let retained = owner
            .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Cons)
            .unwrap();
        let grown = owner
            .grow_stopped(
                vec![retained].into_boxed_slice(),
                B5Growth {
                    young_capacity: 64,
                    old_capacity: 0,
                    cold_capacity: 8,
                },
            )
            .unwrap_or_else(|_| panic!("the original receiver reserves a typed tail"));
        let owner = grown.owner;
        let identity = owner.owner_identity().unwrap();
        let bytes = owner.requested_bytes().unwrap();
        let retained = grown.roots[0];
        let base = RegionSetFragmentInstallVHeapBase {
            young_binary_words: 31,
            old_binary_words: 37,
        };
        let mut transits = Vec::new();
        for _ in 0..if batch { 2 } else { 1 } {
            transits.push(
                owner
                    .prepare_fragment_heap_copy_transit(
                        &domain.lease,
                        fragments.sealed_pid_ref_graph(),
                    )
                    .unwrap(),
            );
        }
        let (owner, roots, exported) = if batch {
            let result = owner
                .install_multi_fragment_copy_with_output(
                    &domain.lease,
                    grown.roots,
                    transits,
                    MultiFragmentOutputPlan::ExportSelectedRoots {
                        expected: 10,
                        incoming_message_copy: None,
                    },
                    base,
                    &OwnedTermImportBatchFaultSelector::default(),
                )
                .unwrap_or_else(|failure| panic!("PID/ref batch: {:?}", failure.rejection));
            assert_eq!(result.source_root_counts.as_ref(), &[5, 5]);
            assert_eq!(result.imported_binary_vheap, B5BinaryVHeapScan::default());
            assert_eq!(
                result.replacement_young_binary_words,
                base.young_binary_words
            );
            assert_eq!(result.replacement_old_binary_words, base.old_binary_words);
            (result.owner, result.existing_roots, result.exported_roots)
        } else {
            let result = owner
                .install_fragment_copy_inner(
                    &domain.lease,
                    grown.roots,
                    transits.pop().unwrap(),
                    base,
                    None,
                    None,
                    None,
                    FragmentHeapCopyFaultSelector::default(),
                )
                .unwrap_or_else(|failure| panic!("PID/ref import: {:?}", failure.rejection));
            assert_eq!(result.imported_binary_vheap, B5BinaryVHeapScan::default());
            assert_eq!(
                result.replacement_young_binary_words,
                base.young_binary_words
            );
            assert_eq!(result.replacement_old_binary_words, base.old_binary_words);
            (result.owner, result.existing_roots, result.exported_roots)
        };
        assert_eq!(owner.owner_identity().unwrap(), identity);
        assert_eq!(owner.requested_bytes().unwrap(), bytes);
        assert_eq!(roots.as_ref(), &[retained]);
        let source = LiveB5Source::open(&owner).unwrap();
        for graph in exported.chunks_exact(5) {
            assert_eq!(graph[0], graph[1]);
            let DecodedExecutionWord::Direct(tuple) = graph[0].decode().unwrap() else {
                panic!("the imported tuple stays direct");
            };
            let (space, index, _) = source
                .direct_coordinate(tuple, RelocationWordLocation::Root(0))
                .unwrap();
            assert_eq!(
                source
                    .word(space, index + 1)
                    .unwrap()
                    .decode_execution()
                    .unwrap(),
                graph[2]
            );
            assert_eq!(
                source
                    .word(space, index + 2)
                    .unwrap()
                    .decode_execution()
                    .unwrap(),
                graph[3]
            );
            assert_eq!(
                source
                    .word(space, index + 3)
                    .unwrap()
                    .decode_execution()
                    .unwrap(),
                graph[2]
            );
            let DecodedExecutionWord::External(pid) = graph[2].decode().unwrap() else {
                panic!("the imported PID retains its qualified descriptor");
            };
            assert_eq!(
                owner
                    .descriptor_reference(NonZeroU32::new(pid.owner_slot()).unwrap())
                    .unwrap()
                    .kind,
                DescriptorRecordKind::ResidentPid,
            );
            let DecodedExecutionWord::External(reference) = graph[3].decode().unwrap() else {
                panic!("the imported ref retains its qualified descriptor");
            };
            let descriptor = owner
                .descriptor_reference(NonZeroU32::new(reference.owner_slot()).unwrap())
                .unwrap();
            match owner.project_descriptor(descriptor).unwrap() {
                ResidentDescriptorView::Ref(value) => {
                    assert_eq!(value.identity.local_parts(&domain.vm), Some(&[23][..]));
                }
                _ => panic!("the imported ref keeps its original identity"),
            }
        }
        trace_b5_reachability(&source, &exported).unwrap();
        owner.close();
    }
}

#[test]
fn fragment_heap_copy_pid_ref_cold_slot_miss_uses_replacement() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: direct_input_with_capacity(2, 64, DirectStartShape::Cons),
            old: direct_input(0, DirectStartShape::Cons),
            resident_descriptors: Box::new([]),
            descriptor_capacity: 0,
        },
    )
    .unwrap();
    let retained = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Cons)
        .unwrap();
    let identity = owner.owner_identity().unwrap();
    assert_eq!(super::b5_families::remaining_cold_slots(&owner), 0);
    let transit = owner
        .prepare_fragment_heap_copy_transit(&domain.lease, fragments.sealed_pid_ref_graph())
        .unwrap();
    let result = owner
        .install_fragment_copy(&domain.lease, vec![retained].into_boxed_slice(), transit)
        .unwrap_or_else(|failure| panic!("cold slot miss: {:?}", failure.rejection));
    assert_ne!(result.owner.owner_identity().unwrap(), identity);
    assert_eq!(result.existing_roots.len(), 1);
    let source = LiveB5Source::open(&result.owner).unwrap();
    trace_b5_reachability(&source, &result.existing_roots).unwrap();
    trace_b5_reachability(&source, &result.exported_roots).unwrap();
    result.owner.close();
}

#[test]
fn fragment_heap_copy_pid_ref_fitting_faults_preserve_original_owner() {
    for fault in [
        FragmentHeapCopyFaultPoint::AfterImportedRecord(1),
        FragmentHeapCopyFaultPoint::AfterImportedSlot(2),
        FragmentHeapCopyFaultPoint::BeforeSwap,
    ] {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young: direct_input(2, DirectStartShape::Cons),
                old: direct_input(0, DirectStartShape::Cons),
                resident_descriptors: Box::new([]),
                descriptor_capacity: 0,
            },
        )
        .unwrap();
        let retained = owner
            .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Cons)
            .unwrap();
        let grown = owner
            .grow_stopped(
                vec![retained].into_boxed_slice(),
                B5Growth {
                    young_capacity: 64,
                    old_capacity: 0,
                    cold_capacity: 8,
                },
            )
            .unwrap_or_else(|_| panic!("the receiver reserves the original typed tail"));
        let owner = grown.owner;
        let projection = owner_projection_state(&owner);
        let roots = grown.roots.clone();
        let roots_pointer = grown.roots.as_ptr();
        let source_retirements = fragments.fragment_domain.lifecycle_snapshot().retirements;
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragments.sealed_pid_ref_graph())
            .unwrap();
        let failure = owner
            .install_fragment_copy_with_fault(&domain.lease, grown.roots, transit, fault)
            .err()
            .expect("the fitting import fault refuses before publication");
        assert_eq!(
            failure.rejection,
            FragmentHeapCopyRejection::Injected(fault)
        );
        assert_eq!(owner_projection_state(&failure.owner), projection);
        assert_eq!(failure.existing_roots.as_ref(), roots.as_ref());
        assert_eq!(failure.existing_roots.as_ptr(), roots_pointer);
        assert_eq!(
            fragments.fragment_domain.lifecycle_snapshot().retirements,
            source_retirements + 1,
        );
        failure.owner.close();
    }
}

#[test]
fn fragment_heap_copy_result_grows_collects_and_closes() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let transit = owner
        .prepare_fragment_heap_copy_transit(&domain.lease, fragments.sealed_alias_numeric_graph())
        .unwrap();
    let success = match owner.install_fragment_copy(&domain.lease, Box::new([]), transit) {
        Ok(success) => success,
        Err(_) => panic!("the closed Fragment graph must install"),
    };
    let source = LiveB5Source::open(&success.owner).unwrap();
    let growth = B5Growth {
        young_capacity: source.descriptor.young_capacity + 4,
        old_capacity: source.descriptor.old_capacity + 2,
        cold_capacity: source.descriptor.cold_capacity + 2,
    };
    let grown = match success.owner.grow_stopped(success.exported_roots, growth) {
        Ok(grown) => grown,
        Err(_) => panic!("the copied graph must remain relocatable"),
    };
    let collected = match grown.owner.collect_stopped(grown.roots) {
        Ok(collected) => collected,
        Err(_) => panic!("the copied graph must remain collectible"),
    };
    let source = LiveB5Source::open(&collected.owner).unwrap();
    for (root_index, root) in collected.roots.iter().copied().enumerate() {
        match root.decode().unwrap() {
            DecodedExecutionWord::Direct(reference) => {
                source
                    .direct_coordinate(reference, RelocationWordLocation::Root(root_index))
                    .unwrap();
            }
            DecodedExecutionWord::External(reference) => {
                source
                    .validate_external(reference, RelocationWordLocation::Root(root_index))
                    .unwrap();
            }
            DecodedExecutionWord::LocalPid { .. }
            | DecodedExecutionWord::Small(_)
            | DecodedExecutionWord::Atom(_)
            | DecodedExecutionWord::EmptyTuple
            | DecodedExecutionWord::Nil => {}
            DecodedExecutionWord::NonValue => panic!("a copied root cannot be nonvalue"),
        }
    }
    collected.owner.close();
}

#[test]
fn fragment_heap_copy_preserves_inhabited_destination_and_root_cohort() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: direct_input_with_capacity(3, 5, DirectStartShape::Boxed),
            old: direct_input_with_capacity(2, 7, DirectStartShape::Cons),
            resident_descriptors: vec![Some(float(1.25))].into_boxed_slice(),
            descriptor_capacity: 2,
        },
    )
    .unwrap();
    let source = LiveB5Source::open(&owner).unwrap();
    let before = source.descriptor;
    assert!(before.old_capacity >= before.old_len + before.young_capacity);
    let before_base = super::b5_families::physical_identity(&owner);
    let young = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let old = owner
        .direct_execution_word_for_test(DirectSpace::Old, 0, DirectKind::Cons)
        .unwrap();
    let cold = ExecutionWord::external(ExternalKind::Boxed, 1, 0).unwrap();
    let (fragment, _) = fragments.sealed_tuple(&[77]);
    let transit = owner
        .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
        .unwrap();
    let success = match owner.install_fragment_copy(
        &domain.lease,
        vec![young, old, cold].into_boxed_slice(),
        transit,
    ) {
        Ok(success) => success,
        Err(_) => panic!("inhabited destination copy must install"),
    };
    let after = LiveB5Source::open(&success.owner).unwrap();
    assert_eq!(success.existing_roots.len(), 3);
    // The ordinary same-VM tuple fits the already vacant tail. Publishing
    // it must preserve both the original backing and every retained root.
    assert_eq!(
        super::b5_families::physical_identity(&success.owner),
        before_base
    );
    assert_eq!(success.existing_roots[0], young);
    assert_eq!(success.existing_roots[1], old);
    assert_eq!(success.existing_roots[2], cold);
    assert!(after.descriptor.young_capacity >= before.young_capacity);
    assert_eq!(after.descriptor.old_capacity, before.old_capacity);
    assert!(after.descriptor.cold_capacity >= before.cold_capacity);
    assert_eq!(after.descriptor.young_len, before.young_len + 2);
    for (root_index, root) in success.existing_roots.iter().copied().enumerate() {
        let location = RelocationWordLocation::Root(root_index);
        match root.decode().unwrap() {
            DecodedExecutionWord::Direct(reference) => {
                after.direct_coordinate(reference, location).unwrap();
            }
            DecodedExecutionWord::External(reference) => {
                after.validate_external(reference, location).unwrap();
            }
            _ => panic!("inhabited fixture roots are storage-backed"),
        }
    }
    let ObjectStorageControl::Header(young_header) = after
        .word(DirectSpace::Young, 0)
        .unwrap()
        .decode_control()
        .unwrap()
    else {
        panic!("rewritten young root must retain its tuple header");
    };
    assert_eq!(young_header.kind(), ObjectKind::Tuple);
    assert_eq!(young_header.payload_words(), 2);
    assert_eq!(
        after
            .word(DirectSpace::Young, 1)
            .unwrap()
            .decode_execution()
            .unwrap(),
        nil_word()
    );
    assert_eq!(
        after
            .word(DirectSpace::Young, 2)
            .unwrap()
            .decode_execution()
            .unwrap(),
        nil_word()
    );
    assert_eq!(
        after
            .word(DirectSpace::Old, 0)
            .unwrap()
            .decode_execution()
            .unwrap(),
        nil_word()
    );
    assert_eq!(
        after
            .word(DirectSpace::Old, 1)
            .unwrap()
            .decode_execution()
            .unwrap(),
        nil_word()
    );
    let DecodedExecutionWord::Direct(imported) = success.exported_roots[0].decode().unwrap() else {
        panic!("imported tuple must be direct");
    };
    let (_, imported_index, _) = after
        .direct_coordinate(imported, RelocationWordLocation::Root(3))
        .unwrap();
    assert_eq!(imported_index, before.young_len);
    match success
        .owner
        .project_descriptor(
            success
                .owner
                .descriptor_reference(NonZeroU32::new(1).unwrap())
                .unwrap(),
        )
        .unwrap()
    {
        ResidentDescriptorView::Float(value) => assert_eq!(value.bits, 1.25_f64.to_bits()),
        _ => panic!("existing cold root must preserve its descriptor"),
    }
    let mut roots = success.existing_roots.to_vec();
    roots.extend(success.exported_roots.iter().copied());
    trace_b5_reachability(&after, &roots).unwrap();
    drop(success.owner);
}

#[test]
fn fragment_heap_copy_catches_unwind_after_drop_bearing_record() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let identity = owner.owner_identity().unwrap();
    let projection = owner_projection_state(&owner);
    let roots = vec![ExecutionWord::small(12).unwrap()].into_boxed_slice();
    let roots_ptr = roots.as_ptr();
    let fragment = fragments.sealed_alias_numeric_graph();
    let transit = owner
        .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
        .unwrap();
    let retirements = fragments.fragment_domain.lifecycle_snapshot().retirements;
    let physical_before = test_lifecycle();
    let failure = match owner.install_fragment_copy_with_fault(
        &domain.lease,
        roots,
        transit,
        FragmentHeapCopyFaultPoint::PanicAfterImportedRecord(2),
    ) {
        Ok(_) => panic!("injected preparation panic must be contained"),
        Err(failure) => failure,
    };
    assert_eq!(
        failure.rejection,
        FragmentHeapCopyRejection::PreparationPanicked
    );
    assert_eq!(failure.owner.owner_identity().unwrap(), identity);
    assert_eq!(owner_projection_state(&failure.owner), projection);
    assert_eq!(failure.existing_roots.as_ptr(), roots_ptr);
    assert_eq!(
        failure.existing_roots.as_ref(),
        &[ExecutionWord::small(12).unwrap()]
    );
    assert_eq!(
        fragments.fragment_domain.lifecycle_snapshot().retirements,
        retirements + 1
    );
    let physical_after = test_lifecycle();
    assert_eq!(
        physical_after.fragment_copy_commits,
        physical_before.fragment_copy_commits
    );
    assert_eq!(
        physical_after.allocations - physical_before.allocations,
        physical_after.deallocations - physical_before.deallocations
    );
    assert_eq!(
        physical_after.initialized_records_dropped - physical_before.initialized_records_dropped,
        2
    );
    drop(failure.owner);
}

#[test]
fn draft_rollback_contains_real_descriptor_and_nested_fragment_panics() {
    let domain = Domain::new();
    let manifest_drops = Arc::new(AtomicUsize::new(0));
    let lease = panicking_native_binary_lease(Arc::clone(&manifest_drops));
    reset_test_lifecycle();
    let payload_before = test_lifecycle().hostile_panic_payload_drops;
    let rejection = RegionSetOwner::build_with_fault(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![Some(native_resource_binary_descriptor(
                BinaryLeaseGeneration::Young,
                lease,
            ))]
            .into_boxed_slice(),
            descriptor_capacity: 1,
        },
        BuildFaultPoint::AfterDescriptorRecord(1),
    )
    .err()
    .expect("the sole-edge descriptor is dropped by draft rollback");
    assert!(matches!(
        rejection,
        B5BuildRejection::Injected(BuildFaultPoint::AfterDescriptorRecord(1))
    ));
    let snapshot = test_lifecycle();
    assert_eq!(manifest_drops.load(Ordering::SeqCst), 1);
    assert_eq!(
        test_lifecycle().hostile_panic_payload_drops - payload_before,
        0
    );
    assert_eq!(snapshot.initialized_records_dropped, 0);
    assert_eq!(snapshot.draft_descriptor_retirement_incidents, 1);
    assert_eq!(
        snapshot.allocations, snapshot.deallocations,
        "the sole safe core retires despite the descriptor incident",
    );
    assert_eq!(snapshot.allocations, 1);
    assert_eq!(snapshot.deallocations, 1);

    let fragments = HamtFragmentDomain::new(&domain.vm);
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![Some(big_int(ResidentBigIntSign::Positive, &[7, 1]))]
                .into_boxed_slice(),
            descriptor_capacity: 3,
        },
    )
    .unwrap();
    let projection = owner_projection_state(&owner);
    let roots =
        vec![ExecutionWord::external(ExternalKind::Boxed, 1, 0).unwrap()].into_boxed_slice();
    let roots_ptr = roots.as_ptr();
    let transit = owner
        .prepare_fragment_heap_copy_transit(&domain.lease, fragments.sealed_native_record_graph())
        .unwrap();
    let retirements = fragments.fragment_domain.lifecycle_snapshot().retirements;
    arm_draft_record_drop_panic(DescriptorRecordKind::ResidentNativeRecord);
    let before = test_lifecycle();
    let failure = match owner.install_fragment_copy_with_fault(
        &domain.lease,
        roots,
        transit,
        FragmentHeapCopyFaultPoint::PanicAfterImportedRecord(2),
    ) {
        Ok(_) => panic!("the independent preparation panic must be contained"),
        Err(failure) => failure,
    };
    assert_eq!(
        failure.rejection,
        FragmentHeapCopyRejection::PreparationPanicked
    );
    assert_eq!(owner_projection_state(&failure.owner), projection);
    assert_eq!(failure.existing_roots.as_ptr(), roots_ptr);
    assert_eq!(
        test_lifecycle().hostile_panic_payload_drops - before.hostile_panic_payload_drops,
        0
    );
    assert_eq!(
        fragments.fragment_domain.lifecycle_snapshot().retirements,
        retirements + 1
    );
    let after = test_lifecycle();
    assert_eq!(
        after.draft_descriptor_retirement_incidents,
        before.draft_descriptor_retirement_incidents + 1
    );
    assert_eq!(
        after.allocations - before.allocations,
        after.deallocations - before.deallocations,
        "the candidate safe core retires despite the nested descriptor incident",
    );
    assert_eq!(after.deallocations, before.deallocations + 1);
    assert_eq!(
        after.initialized_records_dropped,
        before.initialized_records_dropped + 3
    );
    DRAFT_RECORD_DROP_PANIC.with(|selected| assert!(selected.borrow().is_none()));
    failure.owner.close();
}

#[test]
fn copied_flat_atom_order_preserves_independently_rooted_keys_tuple() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let z = atom_registry::intern_atom(&Atom::from_utf8(b"zz_copied_flat_alias").unwrap()).index();
    let a = atom_registry::intern_atom(&Atom::from_utf8(b"aa_copied_flat_alias").unwrap()).index();
    assert!(z < a);
    for fitting in [false, true] {
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let keys_offset = WordOffset::new(0).unwrap();
        let map_offset = WordOffset::new(3).unwrap();
        let structural = proof.structural_fragment_segment(
            segment,
            WordCount::new(8).unwrap(),
            vec![
                proof.fragment_header(ObjectKind::Tuple, 2).unwrap(),
                proof.fragment_atom(a).unwrap(),
                proof.fragment_atom(z).unwrap(),
                proof.fragment_header(ObjectKind::FlatMap, 4).unwrap(),
                FragmentStorageWord::from_region_set_scalar(2),
                proof.fragment_local(FragmentReferenceKind::Boxed, segment, keys_offset),
                proof.fragment_small(11).unwrap(),
                proof.fragment_small(22).unwrap(),
            ],
            vec![
                proof.fragment_object_start(keys_offset, FragmentObjectShape::Tuple),
                proof.fragment_object_start(map_offset, FragmentObjectShape::FlatMap),
            ],
        );
        let roots = [map_offset, keys_offset, keys_offset]
            .map(|offset| proof.fragment_root_location(FragmentRootShape::Boxed, segment, offset));
        let (storage, _) = proof
            .fragment_storage_seal_candidate(vec![structural], roots.to_vec())
            .seal()
            .unwrap()
            .into_parts();
        let fragment = fragments
            .fragment_domain
            .begin_local(
                storage,
                fragments.fragment_domain.empty_local_manifest().unwrap(),
            )
            .unwrap()
            .seal()
            .unwrap();
        let owner = if fitting {
            RegionSetOwner::build(
                &domain.lease,
                FreshB5Input {
                    young: direct_input_with_capacity(0, 128, DirectStartShape::Cons),
                    old: FreshDirectInput::empty(),
                    resident_descriptors: Box::new([]),
                    descriptor_capacity: 0,
                },
            )
            .unwrap()
        } else {
            RegionSetOwner::build_empty(&domain.lease).unwrap()
        };
        let identity = owner.owner_identity().unwrap();
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let success = owner
            .install_fragment_copy(&domain.lease, Box::new([]), transit)
            .unwrap_or_else(|failure| panic!("copy failed: {:?}", failure.rejection));
        let owner = success.owner;
        assert_eq!(owner.owner_identity().unwrap() == identity, fitting);
        let [map, tuple, alias] = success.exported_roots.as_ref() else {
            panic!("original roots")
        };
        assert_eq!(tuple, alias);
        let keys = owner
            .map_update_direct_flat_shape(*map)
            .unwrap()
            .unwrap()
            .keys_tuple;
        assert_ne!(keys, *tuple);
        for (root, expected) in [(keys, [z, a]), (*tuple, [a, z])] {
            for (index, atom) in expected.into_iter().enumerate() {
                let mut word = ExecutionWord::nil();
                assert!(
                    owner
                        .project_owner_tuple_element_into(root, index, &mut word)
                        .unwrap()
                );
                assert_eq!(word, ExecutionWord::atom(atom).unwrap());
            }
        }
        let mut seen = 0;
        owner
            .with_owner_term_ref(*map, |map| {
                map.visit_map_entries(|key, value| {
                    let atom = key.as_atom().unwrap().unwrap();
                    let expected = if atom.as_str() == "aa_copied_flat_alias" {
                        11
                    } else {
                        assert_eq!(atom.as_str(), "zz_copied_flat_alias");
                        22
                    };
                    assert_eq!(value.as_small(), Some(expected));
                    seen += 1;
                    true
                })
                .unwrap()
            })
            .unwrap();
        assert_eq!(seen, 2);
        owner.close();
    }
}
