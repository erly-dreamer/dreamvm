//! B5 family build, fragment-copy and relocation tests.

use super::*;

#[cfg(miri)]
#[test]
fn b5_miri_fragment_copy_alias_numeric_identity_record_rollback_and_retirement() {
    fragment_heap_copy_preserves_aliases_and_numeric_payloads();
    fragment_heap_copy_preserves_vm_local_identity_semantics_and_aliases();
    fragment_heap_copy_external_identities_alias_relocate_collect_and_release_one_incarnation();
    fragment_heap_copy_preserves_exact_reference_shells_through_relocation();
    fragment_heap_copy_identity_faults_are_import_relative_on_inhabited_owner();
    fragment_heap_copy_preserves_native_record_metadata_values_and_aliases();
    fragment_heap_copy_native_record_faults_preserve_inhabited_owner();
    fragment_heap_copy_fun_preserves_metadata_aliases_growth_collection_and_retirement();
    fragment_heap_copy_fun_allocation_and_child_faults_are_failure_atomic();
    fragment_heap_copy_normalizes_large_structural_maps_to_one_canonical_descriptor();
    fragment_heap_copy_rejects_duplicate_structural_map_keys_before_publication();
    fragment_heap_copy_structural_map_faults_are_failure_atomic();
    native_record_copy_binding_rejection_and_receiver_loss_retire_source();
    fragment_heap_copy_uses_full_segment_and_offset_loci();
    fragment_heap_copy_rejection_preserves_destination_and_retires_source();
    fragment_heap_copy_faults_preserve_destination_and_retire_source();
    fragment_heap_copy_success_and_cancellation_retire_exactly_once();
}

#[cfg(miri)]
#[test]
fn b5_miri_fragment_binary_copy_alias_fault_relocation_and_retirement() {
    fragment_heap_copy_installs_inline_binary_families_without_a_cold_owner();
    fragment_heap_copy_installs_one_fresh_lease_for_aliased_binary_locus();
    fragment_heap_copy_leased_bitbinary_and_distinct_loci_keep_exact_slots();
    fragment_heap_copy_binary_allocation_fault_is_pre_candidate_and_atomic();
    fragment_heap_copy_binary_import_has_exact_inhabited_layout_delta();
    fragment_heap_copy_binary_faults_preserve_inhabited_owner_and_source_root();
    fragment_heap_copy_native_source_retires_before_final_b5_owner();
    fragment_heap_copy_writable_and_repacked_charges_survive_grow_and_collect();
}

#[cfg(miri)]
#[test]
fn b5_miri_fragment_resource_copy_alias_fault_relocation_and_retirement() {
    fragment_heap_copy_resource_aliases_share_one_fresh_cold_slot();
    fragment_heap_copy_distinct_resource_loci_keep_distinct_slots_and_state();
    fragment_heap_copy_mixed_binary_resource_order_is_manifest_independent();
    fragment_heap_copy_resource_import_has_exact_inhabited_layout_delta();
    fragment_heap_copy_resource_faults_preserve_inhabited_owner_and_source();
    fragment_heap_copy_existing_relocation_faults_keep_resource_source_live();
    fragment_heap_copy_two_resource_record_slot_faults_retire_both_clones();
    fragment_heap_copy_closed_resource_survives_grow_and_collect();
    fragment_heap_copy_resource_receiver_loss_preserves_external_alias();
}

#[cfg(miri)]
#[test]
fn b5_miri_fragment_magic_copy_alias_fault_relocation_and_retirement() {
    fragment_heap_copy_magic_aliases_and_distinct_loci_have_exact_cold_geometry();
    fragment_heap_copy_resource_magic_order_preserves_exact_descriptor_density();
    fragment_heap_copy_magic_faults_preserve_inhabited_owner_roots_and_shell();
    fragment_heap_copy_magic_existing_relocation_and_two_slot_faults_are_atomic();
    fragment_heap_copy_magic_moves_across_receiver_growth_and_collection_without_save();
}

#[test]
fn fragment_heap_copy_exact_box_overcapacity_is_failure_atomic() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let projection = owner_projection_state(&owner);
    let roots = vec![ExecutionWord::small(88).unwrap()].into_boxed_slice();
    let roots_ptr = roots.as_ptr();
    let (fragment, probe) = fragments.sealed_tuple(&[88]);
    let transit = owner
        .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
        .unwrap();
    let retirements = fragments.fragment_domain.lifecycle_snapshot().retirements;
    arm_exact_box_overcapacity_fault();
    let failure = owner
        .install_fragment_copy(&domain.lease, roots, transit)
        .err()
        .expect("simulated overcapacity must reject before publication");
    assert_eq!(failure.rejection, FragmentHeapCopyRejection::Allocation);
    assert_eq!(failure.retirement_incident, None);
    assert_eq!(owner_projection_state(&failure.owner), projection);
    assert_eq!(failure.existing_roots.as_ptr(), roots_ptr);
    assert_eq!(
        failure.existing_roots.as_ref(),
        &[ExecutionWord::small(88).unwrap()]
    );
    assert_eq!(
        fragments.fragment_domain.lifecycle_snapshot().retirements,
        retirements + 1
    );
    assert!(probe.upgrade().is_none());
    failure.owner.close();
}

/// Independently sum the actual owning container extents, including vacant
/// cold seats and initialized direct suffixes, but no external payload backing.
pub(super) fn physical_requested_bytes(owner: &RegionSetOwner) -> usize {
    let core = owner.core.as_ref().unwrap();
    size_of::<RegionSetCore>()
        + core.young.words.capacity() * size_of::<ObjectStorageWord>()
        + core.young.starts.capacity()
        + core.old.words.capacity() * size_of::<ObjectStorageWord>()
        + core.old.starts.capacity()
        + core.cold.capacity() * size_of::<physical::ColdSlot>()
        + core.literal_origins.capacity() * size_of::<ResidentLiteralOrigin>()
        + physical_boxed_requested_bytes(owner)
}

fn physical_boxed_requested_bytes(owner: &RegionSetOwner) -> usize {
    let core = owner.core.as_ref().unwrap();
    let bytes = core
        .cold
        .iter()
        .map(|slot| match &slot.record {
            physical::ColdRecord::Fun(record) => size_of_val(&**record),

            physical::ColdRecord::MagicRef(record) => size_of_val(&**record),
            physical::ColdRecord::LiteralArea(record) => size_of_val(&**record),
            _ => 0,
        })
        .sum();
    assert_eq!(core.boxed_record_bytes(), bytes);
    bytes
}

pub(super) fn physical_identity(
    owner: &RegionSetOwner,
) -> (usize, usize, usize, usize, usize, usize) {
    let core = owner.core.as_ref().unwrap();
    (
        core::ptr::from_ref(&**core).addr(),
        core.young.words.as_ptr().addr(),
        core.young.starts.as_ptr().addr(),
        core.old.words.as_ptr().addr(),
        core.old.starts.as_ptr().addr(),
        core.cold.as_ptr().addr(),
    )
}

pub(super) fn remaining_cold_slots(owner: &RegionSetOwner) -> usize {
    let core = owner.core.as_ref().unwrap();
    core.cold.capacity() - core.cold.len()
}

fn fresh_requested_bytes(plan: &B5LayoutPlan) -> usize {
    let Some(descriptor) = plan.descriptor else {
        return size_of::<RegionSetCore>();
    };
    size_of::<RegionSetCore>()
        + (descriptor.young_capacity + descriptor.old_capacity) * size_of::<ObjectStorageWord>()
        + descriptor.young_capacity.div_ceil(STARTS_PER_BYTE)
        + descriptor.old_capacity.div_ceil(STARTS_PER_BYTE)
        + descriptor.cold_capacity * size_of::<physical::ColdSlot>()
        + plan
            .records
            .iter()
            .map(|record| match record.kind {
                DescriptorRecordKind::ResidentFun => size_of::<ResidentFunDescriptor>(),
                DescriptorRecordKind::ResidentMagicRef => size_of::<ContainedMagicRefDescriptor>(),
                _ => 0,
            })
            .sum::<usize>()
}

#[test]
fn b5_boxed_extent_accounting_withdraws_before_contained_retirement() {
    let domain = Domain::new();
    assert_eq!(size_of::<DraftRecordDropPanicPayload>(), 0);
    for hostile in [false, true] {
        let mut owner = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young: FreshDirectInput::empty(),
                old: FreshDirectInput::empty(),
                resident_descriptors: vec![
                    Some(fun(&domain, Box::new([]))),
                    Some(native_record(2)),
                ]
                .into_boxed_slice(),
                hamt_descriptors: Box::new([]),
                descriptor_capacity: 7,
            },
        )
        .unwrap();
        let expected = size_of::<ResidentFunDescriptor>();
        assert_eq!(physical_boxed_requested_bytes(&owner), expected);
        if hostile {
            arm_draft_record_drop_panic(DescriptorRecordKind::ResidentFun);
        }
        let before = test_lifecycle();
        let core = owner.core.as_mut().unwrap();
        assert_eq!(
            core.retire_records(),
            hostile.then_some(B5RetirementIncident::Descriptor(0))
        );
        assert_eq!(core.boxed_record_bytes(), 0);
        assert!(core.cold.is_empty());
        assert_eq!(core.retire_records(), None);
        assert_eq!(
            test_lifecycle().initialized_records_dropped - before.initialized_records_dropped,
            2
        );
        assert_eq!(
            test_lifecycle().hostile_panic_payload_drops - before.hostile_panic_payload_drops,
            0
        );
        owner.close();
    }
}

#[test]
fn b5_safe_core_owns_initialized_buffers_and_typed_cold_seats() {
    let domain = Domain::new();
    let report = |case: &str, owner: &RegionSetOwner| {
        let core = owner.core.as_ref().unwrap();
        eprintln!(
            "safe_density case={case} requested_bytes={} boxed_requested_bytes={} occupied_cold_words={} cold_len={} cold_capacity={} young_len={} young_words_capacity={} young_starts_capacity={} old_len={} old_words_capacity={} old_starts_capacity={} owner_bytes={} core_bytes={} cold_record_bytes={} cold_slot_bytes={}",
            owner.requested_bytes().unwrap(),
            physical_boxed_requested_bytes(owner),
            owner.occupied_cold_record_words(),
            core.cold.len(),
            core.cold.capacity(),
            core.descriptor.young_len,
            core.young.words.capacity(),
            core.young.starts.capacity(),
            core.descriptor.old_len,
            core.old.words.capacity(),
            core.old.starts.capacity(),
            size_of::<RegionSetOwner>(),
            size_of::<RegionSetCore>(),
            size_of::<physical::ColdRecord>(),
            size_of::<physical::ColdSlot>(),
        );
        assert_eq!(
            owner.requested_bytes().unwrap(),
            physical_requested_bytes(owner)
        );
        assert_eq!(
            owner.occupied_cold_record_words(),
            (core.cold.len() * size_of::<physical::ColdRecord>()
                + physical_boxed_requested_bytes(owner))
            .div_ceil(BEAM_WORD_BYTES),
        );
    };
    let empty = RegionSetOwner::build_empty(&domain.lease).unwrap();
    report("empty", &empty);
    assert_eq!(empty.requested_bytes().unwrap(), size_of::<RegionSetCore>());
    let core = empty.core.as_ref().unwrap();
    assert!(core.young.words.is_empty());
    assert!(core.old.words.is_empty());
    assert!(core.cold.is_empty());
    assert_eq!(core.cold.capacity(), 0);
    assert_eq!(empty.occupied_cold_record_words(), 0);
    empty.close();

    let reserved = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 7,
        },
    )
    .unwrap();
    report("reserved_empty_c7", &reserved);
    assert_eq!(remaining_cold_slots(&reserved), 7);
    assert_eq!(reserved.occupied_cold_record_words(), 0);
    assert_eq!(
        reserved.requested_bytes().unwrap(),
        size_of::<RegionSetCore>() + 7 * size_of::<physical::ColdSlot>()
    );
    reserved.close();

    let mut input = inhabited_input();
    input.young.capacity = 7;
    input.old.capacity = 5;
    input.descriptor_capacity = 6;
    let plan = B5LayoutPlan::prepare(&input).unwrap();
    let expected = fresh_requested_bytes(&plan);
    let owner = RegionSetOwner::build(&domain.lease, input).unwrap();
    let source = LiveB5Source::open(&owner).unwrap();
    assert_eq!(owner.requested_bytes().unwrap(), expected);
    report("mixed_y7_o5_c6", &owner);
    eprintln!(
        "safe_region_owner owner_bytes={} core_bytes={} cold_record_bytes={} cold_slot_bytes={} fixture_requested_bytes={}",
        size_of::<RegionSetOwner>(),
        size_of::<RegionSetCore>(),
        size_of::<physical::ColdRecord>(),
        size_of::<physical::ColdSlot>(),
        owner.requested_bytes().unwrap(),
    );
    macro_rules! report_size {
        ($($ty:ty),+ $(,)?) => { $(eprintln!("safe_variant {}={}", stringify!($ty), size_of::<$ty>());)+ };
    }
    report_size!(
        ResidentBigIntDescriptor,
        ResidentFloatDescriptor,
        ResidentRefDescriptor,
        ResidentMagicRefDescriptor,
        ContainedMagicRefDescriptor,
        ResidentPortDescriptor,
        ResidentResourceDescriptor,
        ContainedResourceDescriptor,
        ResidentPidDescriptor,
        ResidentFunDescriptor,
        ResidentFlatMapDescriptor,
        ResidentMapOriginDescriptor,
        ResidentBinaryLeaseDescriptor,
        ResidentMatchContextDescriptor,
        ResidentNativeRecordDescriptor,
        HamtDescriptor,
        OriginAllocator,
        CanonicalDescriptor,
        PublicationTargetMarker,
        physical::DirectBuffer
    );
    let core = owner.core.as_ref().unwrap();
    eprintln!(
        "safe_core_fields marker={} descriptor={} young={} old={} cold_header={} literal_header={} box_header={}",
        size_of_val(&core.marker),
        size_of_val(&core.descriptor),
        size_of_val(&core.young),
        size_of_val(&core.old),
        size_of_val(&core.cold),
        size_of_val(&core.literal_origins),
        size_of::<ControlBox<RegionSetCore, OriginAllocator>>()
    );
    for capacity in [1, 7] {
        let (resource_ref, close_calls, resource_drops) = resource_fixture(None);
        for (name, record) in [
            ("float", float(1.5)),
            ("ref", reference(&domain, [1, 0, 0])),
            ("resource", resource(resource_ref)),
        ] {
            let small = RegionSetOwner::build(
                &domain.lease,
                FreshB5Input {
                    young: FreshDirectInput::empty(),
                    old: FreshDirectInput::empty(),
                    resident_descriptors: vec![Some(record)].into_boxed_slice(),
                    hamt_descriptors: Box::new([]),
                    descriptor_capacity: capacity,
                },
            )
            .unwrap();
            assert_eq!(small.core.as_ref().unwrap().cold.capacity(), capacity);
            assert_eq!(physical_boxed_requested_bytes(&small), 0);
            report(name, &small);
            small.close();
        }
        assert_eq!(close_calls.load(Ordering::SeqCst), 0);
        assert_eq!(resource_drops.load(Ordering::SeqCst), 1);
    }
    let (payload, saves, magic_drops) = tracked_magic_payload(None);
    for (name, record, boxed_bytes) in [
        (
            "fun_c1",
            fun(&domain, Box::new([])),
            size_of::<ResidentFunDescriptor>(),
        ),
        ("native_record_c1", native_record(2), 0),
        (
            "magic_ref_c1",
            magic_reference_input(domain.vm.mint_ref_words(&[2]).unwrap(), payload),
            size_of::<ContainedMagicRefDescriptor>(),
        ),
    ] {
        let before = test_lifecycle();
        let large = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young: FreshDirectInput::empty(),
                old: FreshDirectInput::empty(),
                resident_descriptors: vec![Some(record)].into_boxed_slice(),
                hamt_descriptors: Box::new([]),
                descriptor_capacity: 1,
            },
        )
        .unwrap();
        assert_eq!(large.core.as_ref().unwrap().cold.len(), 1);
        assert_eq!(large.core.as_ref().unwrap().cold.capacity(), 1);
        assert_eq!(physical_boxed_requested_bytes(&large), boxed_bytes);
        report(name, &large);
        large.close();
        assert_eq!(
            test_lifecycle().initialized_records_dropped - before.initialized_records_dropped,
            1
        );
        assert_eq!(test_lifecycle().deallocations - before.deallocations, 1);
    }
    assert_eq!(saves.load(Ordering::SeqCst), 0);
    assert_eq!(magic_drops.load(Ordering::SeqCst), 1);
    for (name, young, old) in [
        (
            "young_only_y7",
            direct_input_with_capacity(2, 7, DirectStartShape::Boxed),
            FreshDirectInput::empty(),
        ),
        (
            "old_only_o5",
            FreshDirectInput::empty(),
            direct_input_with_capacity(2, 5, DirectStartShape::Cons),
        ),
    ] {
        let direct = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young,
                old,
                resident_descriptors: Box::new([]),
                hamt_descriptors: Box::new([]),
                descriptor_capacity: 0,
            },
        )
        .unwrap();
        report(name, &direct);
        direct.close();
    }
    assert_eq!(
        owner.requested_bytes().unwrap(),
        physical_requested_bytes(&owner)
    );
    for space in [DirectSpace::Young, DirectSpace::Old] {
        let buffer = source.core.direct(space);
        let capacity = match space {
            DirectSpace::Young => source.descriptor.young_capacity,
            DirectSpace::Old => source.descriptor.old_capacity,
        };
        assert_eq!(buffer.words.len(), capacity);
        assert_eq!(buffer.starts.len(), capacity.div_ceil(STARTS_PER_BYTE));
        for index in 0..capacity {
            assert_eq!(
                buffer.pointer(index).unwrap(),
                NonNull::from(&buffer.words[index])
            );
        }
        assert_eq!(
            buffer.pointer(capacity),
            Err(B5ProjectionRejection::IndexOutOfBounds)
        );
        let len = match space {
            DirectSpace::Young => source.descriptor.young_len,
            DirectSpace::Old => source.descriptor.old_len,
        };
        for index in len..capacity {
            assert_eq!(buffer.words[index], ObjectStorageWord::uninitialized());
            assert_eq!(
                buffer.start(index).unwrap(),
                DirectStartMetadata::heap(DirectStartShape::Vacant)
            );
        }
    }
    assert_eq!(plan.records.len(), 2);
    assert_eq!(
        owner.occupied_cold_record_words(),
        (2 * size_of::<physical::ColdRecord>()).div_ceil(BEAM_WORD_BYTES)
    );
    for (index, plan_record) in plan.records.iter().enumerate() {
        let (_, qualified, record) = source.record_pointer(index).unwrap();
        assert_eq!(plan_record.index, index);
        assert_eq!(qualified.index, index);
        assert_eq!(qualified.kind, record.kind());
        assert_eq!(qualified.kind, plan_record.kind);
        assert!(core::ptr::eq(record, &source.core.cold[index].record));
    }
    assert!(matches!(
        source.core.cold[0].record,
        physical::ColdRecord::FlatMap(_)
    ));
    assert!(matches!(
        source.core.cold[1].record,
        physical::ColdRecord::NativeRecord(_)
    ));
    owner.close();
}

#[test]
fn resident_fun_rejects_wide_local_state_and_noncanonical_creator() {
    let domain = Domain::new();
    let foreign = Domain::new();
    let descriptor = |arity, child_count, creator: Option<Pid>| ResidentFunDescriptor {
        module: atom("resident_fun_boundary_module"),
        function: atom("resident_fun_boundary_function"),
        creator,
        children: ResidentChildren::new(vec![nil_word(); child_count].into_boxed_slice()),
        new_uniq: None,
        arity,
        fun_label: 1,
        index: 1,
        old_index: -1,
        old_uniq: 1,
        carrier: FunCarrier::Local,
    };
    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    assert!(
        descriptor(255, 255, Some(domain.vm.mint_pid(0, 0).unwrap()))
            .validate_marker(owner.publication_marker().unwrap())
            .is_ok()
    );
    for invalid in [
        descriptor(256, 0, None),
        descriptor(1, 256, None),
        descriptor(1, 0, Some(domain.vm.mint_pid(1, 0).unwrap())),
    ] {
        assert_eq!(
            invalid.validate(),
            Err(DescriptorPayloadRejection::InvalidFun)
        );
    }
    let foreign_creator = descriptor(1, 0, Some(foreign.vm.mint_pid(0, 0).unwrap()));
    assert_eq!(
        foreign_creator.validate_marker(owner.publication_marker().unwrap()),
        Err(DescriptorPayloadRejection::InvalidFun)
    );
    owner.close();
}

#[test]
fn b5_family_admission_and_owner_descriptor_layout_are_exhaustive() {
    assert_eq!(
        TermFamily::ALL.map(b5_family_admission),
        [
            B5FamilyAdmission::Immediate,
            B5FamilyAdmission::DirectCons,
            B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::ResidentBigInt,),
            B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::ResidentFloat),
            B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::ResidentRef),
            B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::ResidentMagicRef,),
            B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::ResidentFun),
            B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::ResidentPort),
            B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::ResidentResource),
            B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::ResidentPid),
            B5FamilyAdmission::DirectTuple,
            B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::ResidentFlatMap),
            B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::HamtMap),
            B5FamilyAdmission::DirectBinaryWindow,
            B5FamilyAdmission::DirectBinaryWindow,
            B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::ResidentMatchContext,),
            B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::ResidentNativeRecord,),
        ]
    );

    let domain = Domain::new();
    let input = all_admitted_input(&domain);
    let plan = B5LayoutPlan::prepare(&input).unwrap();
    assert_eq!(
        plan.records
            .iter()
            .map(|record| record.kind)
            .collect::<Vec<_>>(),
        DescriptorRecordKind::ALL
    );
    let owner = RegionSetOwner::build(&domain.lease, input).unwrap();
    let source = LiveB5Source::open(&owner).unwrap();
    for (index, plan_record) in plan.records.iter().enumerate() {
        let (_, qualified, record) = source.record_pointer(index).unwrap();
        assert_eq!(plan_record.index, index);
        assert_eq!(qualified.index, index);
        assert_eq!(record.kind(), plan_record.kind);
        assert!(core::ptr::eq(record, &source.core.cold[index].record));
    }
    owner.close();
}

#[test]
fn b5_magic_ref_owner_preserves_every_constructible_shell_and_exact_layout() {
    let domain = Domain::new();
    let token = domain.vm.begin_distribution_incarnation().unwrap();
    let node = NodeName::parse("b5-magic@identity.test").unwrap();
    let mut reservation = NodeIdentityReservation::select(node, 51);
    domain
        .vm
        .activate_distribution(&token, &mut reservation)
        .unwrap();

    let local_shells = vec![
        domain.vm.mint_ref_words(&[1]).unwrap(),
        domain.vm.mint_ref_words(&[2, 3]).unwrap(),
        domain.vm.mint_ref_words(&[4, 5, 6]).unwrap(),
        domain.vm.mint_ref_words(&[7, 8, 9, 10]).unwrap(),
        domain.vm.mint_ref_words(&[11, 12, 13, 14, 15]).unwrap(),
        domain
            .vm
            .mint_magic_ref(crate::magic_ref_counter_words(16))
            .unwrap(),
        domain.vm.mint_pid_ref([17, 1 << 16, 0, 0x43, 0]).unwrap(),
        Ref::from_internal(domain.vm.clone(), &[18, 1 << 16, 19]),
        Ref::from_internal(domain.vm.clone(), &[20, (1 << 16) | (1 << 17), 21]),
        Ref::from_internal(domain.vm.clone(), &[22, (1 << 16) | (1 << 17), 23, 24, 25]),
    ];
    let current_external = Ref::external(local_shells[2].to_erly());
    assert!(!current_external.is_internal());
    assert_eq!(current_external.node_atom(), local_shells[2].node_atom());
    assert_eq!(current_external.creation(), local_shells[2].creation());
    let mut external_shells = Vec::new();
    for (class, marker) in [0, 1 << 16, 1 << 17, (1 << 16) | (1 << 17)]
        .into_iter()
        .enumerate()
    {
        for len in 1..=erly_symbols::REF_MAX_IDS {
            let ids = [31 + class as u32, marker, 32, 0, 33];
            external_shells.push(Ref::external(
                erly_symbols::Ref::new(Atom::known("external-magic@identity.test"), 9, &ids[..len])
                    .unwrap(),
            ));
        }
    }
    external_shells.push(current_external);

    let empty = B5LayoutPlan::prepare(&FreshB5Input::empty()).unwrap();
    let reserved = B5LayoutPlan::prepare(&FreshB5Input {
        young: FreshDirectInput::empty(),
        old: FreshDirectInput::empty(),
        resident_descriptors: Box::new([]),
        hamt_descriptors: Box::new([]),
        descriptor_capacity: 1,
    })
    .unwrap();
    let one = B5LayoutPlan::prepare(&magic_only_input(
        local_shells[0].clone(),
        MagicPayload::new(Arc::new(1_u64)),
        1,
    ))
    .unwrap();
    let two = B5LayoutPlan::prepare(&FreshB5Input {
        young: FreshDirectInput::empty(),
        old: FreshDirectInput::empty(),
        resident_descriptors: vec![
            Some(magic_reference_input(
                local_shells[0].clone(),
                MagicPayload::new(Arc::new(2_u64)),
            )),
            Some(magic_reference_input(
                local_shells[1].clone(),
                MagicPayload::new(Arc::new(3_u64)),
            )),
        ]
        .into_boxed_slice(),
        hamt_descriptors: Box::new([]),
        descriptor_capacity: 2,
    })
    .unwrap();
    let mixed = B5LayoutPlan::prepare(&FreshB5Input {
        young: FreshDirectInput::empty(),
        old: FreshDirectInput::empty(),
        resident_descriptors: vec![
            Some(ordinary_resource()),
            Some(magic_reference_input(
                local_shells[0].clone(),
                MagicPayload::new(Arc::new(4_u64)),
            )),
        ]
        .into_boxed_slice(),
        hamt_descriptors: Box::new([]),
        descriptor_capacity: 2,
    })
    .unwrap();
    assert_eq!(size_of::<Ref>(), 40);
    assert_eq!(size_of::<MagicPayload>(), 24);
    assert_eq!(size_of::<ResidentMagicRefDescriptor>(), 64);
    assert_eq!(size_of::<ContainedMagicRefDescriptor>(), 64);
    assert_eq!(fresh_requested_bytes(&empty), size_of::<RegionSetCore>());
    assert_eq!(
        fresh_requested_bytes(&one) - fresh_requested_bytes(&reserved),
        size_of::<ContainedMagicRefDescriptor>()
    );
    assert_eq!(
        fresh_requested_bytes(&two) - fresh_requested_bytes(&mixed),
        size_of::<ContainedMagicRefDescriptor>()
    );
    assert_eq!(
        fresh_requested_bytes(&two) - fresh_requested_bytes(&one),
        size_of::<physical::ColdSlot>() + size_of::<ContainedMagicRefDescriptor>()
    );
    assert_eq!(one.records[0].index, 0);
    assert_eq!(two.records[0].index, 0);
    assert_eq!(two.records[1].index, 1);
    assert_eq!(mixed.records[0].index, 0);
    assert_eq!(mixed.records[1].index, 1);

    let built_two = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(magic_reference_input(
                    local_shells[0].clone(),
                    MagicPayload::new(Arc::new(5_u64)),
                )),
                Some(magic_reference_input(
                    local_shells[1].clone(),
                    MagicPayload::new(Arc::new(6_u64)),
                )),
            ]
            .into_boxed_slice(),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 2,
        },
    )
    .unwrap();
    assert_eq!(
        built_two.requested_bytes().unwrap(),
        physical_requested_bytes(&built_two)
    );
    built_two.close();

    for identity in local_shells.into_iter().chain(external_shells) {
        let expected = identity.clone();
        let expected_internal = identity.is_internal();
        let (payload, saves, drops) = tracked_magic_payload(None);
        let payload_alias = payload.clone();
        let owner =
            RegionSetOwner::build(&domain.lease, magic_only_input(identity, payload, 1)).unwrap();
        let reference = owner
            .descriptor_reference(NonZeroU32::new(1).unwrap())
            .unwrap();
        assert_eq!(reference.kind, DescriptorRecordKind::ResidentMagicRef);
        match owner.project_descriptor(reference).unwrap() {
            ResidentDescriptorView::MagicRef(descriptor) => {
                assert_eq!(descriptor.identity, expected);
                assert_eq!(descriptor.identity.is_internal(), expected_internal);
                assert_eq!(descriptor.identity.ids(), expected.ids());
                assert!(descriptor.payload.same_shell(&payload_alias));
            }
            _ => panic!("the qualified MagicRef slot must project its exact shell"),
        }
        let stale = DescriptorReference {
            generation: reference.generation.successor().unwrap(),
            ..reference
        };
        assert!(matches!(
            owner.project_descriptor(stale),
            Err(B5ProjectionRejection::SlotGenerationMismatch { .. })
        ));
        let wrong_kind = DescriptorReference {
            kind: DescriptorRecordKind::ResidentRef,
            ..reference
        };
        assert!(matches!(
            owner.project_descriptor(wrong_kind),
            Err(B5ProjectionRejection::RecordKindMismatch { .. })
        ));
        assert_eq!(
            owner.requested_bytes().unwrap(),
            physical_requested_bytes(&owner)
        );
        assert_eq!(saves.load(Ordering::SeqCst), 0);
        owner.close();
        assert_eq!(saves.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        drop(payload_alias);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn b5_magic_ref_foreign_internal_preflight_uses_dense_physical_slot() {
    let domain = Domain::new();
    let foreign = Domain::new();
    let (payload, saves, drops) = tracked_magic_payload(None);
    let input = FreshB5Input {
        young: FreshDirectInput::empty(),
        old: FreshDirectInput::empty(),
        resident_descriptors: vec![Some(magic_reference_input(
            foreign.vm.mint_ref_words(&[71]).unwrap(),
            payload,
        ))]
        .into_boxed_slice(),
        hamt_descriptors: vec![hamt_descriptor(&domain, 0)].into_boxed_slice(),
        descriptor_capacity: 2,
    };
    reset_test_lifecycle();
    let rejection = RegionSetOwner::build(&domain.lease, input)
        .err()
        .expect("a foreign Internal MagicRef rejects before the B5 clock");
    assert!(matches!(
        rejection,
        B5BuildRejection::ForeignInternalMagicRef { one_based_slot: 2 }
    ));
    assert_eq!(saves.load(Ordering::SeqCst), 0);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    assert_eq!(test_lifecycle().allocation_attempts, 0);
    assert_eq!(test_lifecycle().allocations, 0);

    for (hamt_slot, magic_slot) in [(0, 2), (1, 1)] {
        let foreign_store = persistent_store(&foreign);
        let (payload, saves, drops) = tracked_magic_payload(None);
        let input = FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![Some(magic_reference_input(
                foreign.vm.mint_ref_words(&[72]).unwrap(),
                payload,
            ))]
            .into_boxed_slice(),
            hamt_descriptors: vec![hamt_descriptor_for_store(&foreign_store, hamt_slot)]
                .into_boxed_slice(),
            descriptor_capacity: 2,
        };
        reset_test_lifecycle();
        let rejection = RegionSetOwner::build(&domain.lease, input)
            .err()
            .expect("physical descriptor order selects the first foreign identity");
        if hamt_slot == 0 {
            assert!(matches!(
                rejection,
                B5BuildRejection::ForeignPersistentMapStore { one_based_slot: 1 }
            ));
        } else {
            assert!(matches!(
                rejection,
                B5BuildRejection::ForeignInternalMagicRef { one_based_slot }
                    if one_based_slot == magic_slot
            ));
        }
        assert_eq!(saves.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert_eq!(test_lifecycle().allocation_attempts, 0);
    }
}

#[test]
fn b5_magic_ref_prepublication_failures_contain_hostile_payloads() {
    let domain = Domain::new();
    let foreign = Domain::new();
    for (fault, foreign_identity, capacity) in [
        (None, false, 0),
        (None, true, 1),
        (Some(BuildFaultPoint::BeforeAllocation), false, 1),
        (Some(BuildFaultPoint::AfterHeader), false, 1),
        (Some(BuildFaultPoint::AfterDescriptor), false, 1),
        (Some(BuildFaultPoint::AfterDescriptorRecord(1)), false, 1),
        (Some(BuildFaultPoint::AfterDescriptorSlot(1)), false, 1),
        (Some(BuildFaultPoint::BeforePublication), false, 1),
        (
            Some(BuildFaultPoint::CorruptLayoutControlBeforeValidation),
            false,
            1,
        ),
        (
            Some(BuildFaultPoint::CorruptSlotControlBeforeValidation),
            false,
            1,
        ),
    ] {
        let panic_payload_drops = Arc::new(AtomicUsize::new(0));
        let (payload, saves, drops) = tracked_magic_payload(Some(Arc::clone(&panic_payload_drops)));
        let identity = if foreign_identity {
            foreign.vm.mint_ref_words(&[81]).unwrap()
        } else {
            domain.vm.mint_ref_words(&[82]).unwrap()
        };
        reset_test_lifecycle();
        let result = match fault {
            Some(fault) => RegionSetOwner::build_with_fault(
                &domain.lease,
                magic_only_input(identity, payload, capacity),
                fault,
            ),
            None => {
                RegionSetOwner::build(&domain.lease, magic_only_input(identity, payload, capacity))
            }
        };
        let rejection = result
            .err()
            .expect("the selected MagicRef build boundary rejects");
        match fault {
            Some(BuildFaultPoint::CorruptLayoutControlBeforeValidation) => assert!(matches!(
                rejection,
                B5BuildRejection::InvalidAllocationLayout
            )),
            Some(BuildFaultPoint::CorruptSlotControlBeforeValidation) => assert!(matches!(
                rejection,
                B5BuildRejection::InvalidAllocationLayout
            )),
            Some(fault) => {
                assert!(matches!(rejection, B5BuildRejection::Injected(actual) if actual == fault));
            }
            None if foreign_identity => assert!(matches!(
                rejection,
                B5BuildRejection::ForeignInternalMagicRef { one_based_slot: 1 }
            )),
            None => assert!(matches!(
                rejection,
                B5BuildRejection::ColdLengthExceedsCapacity {
                    len: 1,
                    capacity: 0
                }
            )),
        }
        let lifecycle = test_lifecycle();
        let allocated = fault.is_some_and(|fault| fault != BuildFaultPoint::BeforeAllocation);
        let published_record = fault.is_some_and(|fault| {
            matches!(
                fault,
                BuildFaultPoint::AfterDescriptorRecord(1)
                    | BuildFaultPoint::AfterDescriptorSlot(1)
                    | BuildFaultPoint::BeforePublication
                    | BuildFaultPoint::CorruptLayoutControlBeforeValidation
                    | BuildFaultPoint::CorruptSlotControlBeforeValidation
            )
        });
        assert_eq!(lifecycle.allocations, usize::from(allocated));
        assert_eq!(lifecycle.deallocations, usize::from(allocated));
        assert_eq!(lifecycle.draft_descriptor_retirement_incidents, 0);
        assert_eq!(
            lifecycle.initialized_records_dropped,
            usize::from(published_record)
        );
        assert_eq!(saves.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert_eq!(panic_payload_drops.load(Ordering::SeqCst), 0);
    }

    let closing = Domain::new();
    closing.owner.begin_close();
    let panic_payload_drops = Arc::new(AtomicUsize::new(0));
    let (payload, saves, drops) = tracked_magic_payload(Some(Arc::clone(&panic_payload_drops)));
    reset_test_lifecycle();
    let rejection = RegionSetOwner::build(
        &closing.lease,
        magic_only_input(closing.vm.mint_ref_words(&[83]).unwrap(), payload, 1),
    )
    .err()
    .expect("a closing term domain rejects before allocation");
    assert!(matches!(
        rejection,
        B5BuildRejection::TermDomain(TermDomainClockRejection::Closing)
    ));
    assert_eq!(test_lifecycle().allocation_attempts, 0);
    assert_eq!(test_lifecycle().draft_descriptor_retirement_incidents, 0);
    assert_eq!(saves.load(Ordering::SeqCst), 0);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    assert_eq!(panic_payload_drops.load(Ordering::SeqCst), 0);
}

#[test]
fn b5_magic_ref_relocation_faults_preserve_source_shell_without_save() {
    let domain = Domain::new();
    for fault in [
        RelocationFaultPoint::AfterDescriptorPayloadClone(1),
        RelocationFaultPoint::AfterDescriptorRecord(1),
        RelocationFaultPoint::AfterDescriptorSlot(1),
        RelocationFaultPoint::BeforeSwap,
    ] {
        let identity = domain
            .vm
            .mint_magic_ref(crate::magic_ref_counter_words(91))
            .unwrap();
        let expected = identity.clone();
        let (payload, saves, drops) = tracked_magic_payload(None);
        let payload_alias = payload.clone();
        let owner =
            RegionSetOwner::build(&domain.lease, magic_only_input(identity, payload, 1)).unwrap();
        let source = owner
            .descriptor_reference(NonZeroU32::new(1).unwrap())
            .unwrap();
        reset_test_lifecycle();
        let failure = owner
            .grow_stopped_with_fault(
                vec![external_word(1)].into_boxed_slice(),
                B5Growth {
                    young_capacity: 1,
                    old_capacity: 1,
                    cold_capacity: 2,
                },
                fault,
            )
            .err()
            .expect("the selected MagicRef relocation boundary rejects");
        assert!(matches!(
            failure.rejection,
            B5RelocationRejection::Injected(actual) if actual == fault
        ));
        assert_eq!(failure.roots.as_ref(), [external_word(1)]);
        match failure.owner.project_descriptor(source).unwrap() {
            ResidentDescriptorView::MagicRef(descriptor) => {
                assert_eq!(descriptor.identity, expected);
                assert!(descriptor.payload.same_shell(&payload_alias));
            }
            _ => panic!("relocation failure preserves the source MagicRef"),
        }
        assert_eq!(saves.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        assert_eq!(test_lifecycle().relocation_commits, 0);
        failure.owner.close();
        assert_eq!(saves.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        drop(payload_alias);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn b5_miri_magic_ref_grow_and_collect_preserve_exact_shell_without_save() {
    let domain = Domain::new();
    let identity = Ref::external(
        erly_symbols::Ref::new(
            Atom::known("miri-magic@identity.test"),
            7,
            &[93, (1 << 16) | (1 << 17), 0, 0x43, 0],
        )
        .unwrap(),
    );
    let expected = identity.clone();
    let (payload, saves, drops) = tracked_magic_payload(None);
    let payload_alias = payload.clone();
    let owner =
        RegionSetOwner::build(&domain.lease, magic_only_input(identity, payload, 1)).unwrap();
    let source = owner
        .descriptor_reference(NonZeroU32::new(1).unwrap())
        .unwrap();
    let grown = owner
        .grow_stopped(
            vec![external_word(1), external_word(1)].into_boxed_slice(),
            B5Growth {
                young_capacity: 1,
                old_capacity: 1,
                cold_capacity: 2,
            },
        )
        .ok()
        .expect("a MagicRef owner grows without changing its shell");
    assert_eq!(grown.retirement_incident, None);
    assert!(matches!(
        grown.owner.project_descriptor(source),
        Err(B5ProjectionRejection::ScopeEpochMismatch { .. })
    ));
    let grown_reference = grown
        .owner
        .descriptor_reference(NonZeroU32::new(1).unwrap())
        .unwrap();
    match grown.owner.project_descriptor(grown_reference).unwrap() {
        ResidentDescriptorView::MagicRef(descriptor) => {
            assert_eq!(descriptor.identity, expected);
            assert!(!descriptor.identity.is_internal());
            assert!(descriptor.payload.same_shell(&payload_alias));
        }
        _ => panic!("growth preserves the exact MagicRef descriptor"),
    }
    assert_eq!(saves.load(Ordering::SeqCst), 0);

    let collected = grown
        .owner
        .collect_stopped(grown.roots)
        .ok()
        .expect("aliased MagicRef roots collect to one fresh descriptor");
    assert_eq!(collected.retirement_incident, None);
    assert_eq!(collected.report.reachable_descriptors, 1);
    assert_eq!(
        collected.roots.as_ref(),
        [external_word(1), external_word(1)]
    );
    let fresh = collected
        .owner
        .descriptor_reference(NonZeroU32::new(1).unwrap())
        .unwrap();
    assert_eq!(
        fresh.generation,
        DescriptorSlotGeneration::INITIAL,
        "a surviving descriptor at the same dense slot retains its generation"
    );
    match collected.owner.project_descriptor(fresh).unwrap() {
        ResidentDescriptorView::MagicRef(descriptor) => {
            assert_eq!(descriptor.identity, expected);
            assert!(!descriptor.identity.is_internal());
            assert!(descriptor.payload.same_shell(&payload_alias));
        }
        _ => panic!("collection preserves the exact MagicRef descriptor"),
    }
    assert_eq!(fresh.owner_generation, source.owner_generation);
    assert_ne!(fresh.scope_epoch, grown_reference.scope_epoch);
    assert_eq!(fresh.one_based_slot, source.one_based_slot);
    assert_eq!(fresh.generation, source.generation);
    assert_eq!(fresh.kind, source.kind);
    assert_eq!(saves.load(Ordering::SeqCst), 0);
    collected.owner.close();
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    drop(payload_alias);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

#[test]
fn b5_magic_ref_hostile_unreachable_and_terminal_retirement_are_contained() {
    let domain = Domain::new();
    let panic_payload_drops = Arc::new(AtomicUsize::new(0));
    let (payload, saves, drops) = tracked_magic_payload(Some(Arc::clone(&panic_payload_drops)));
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(magic_reference_input(
                    domain.vm.mint_ref_words(&[95]).unwrap(),
                    payload,
                )),
                Some(big_int(ResidentBigIntSign::Positive, &[17])),
            ]
            .into_boxed_slice(),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 3,
        },
    )
    .unwrap();
    reset_test_lifecycle();
    let success = owner
        .collect_stopped(vec![external_word(2)].into_boxed_slice())
        .ok()
        .expect("a hostile unreachable MagicRef cannot prevent collection");
    assert_eq!(success.retirement_incident, None);
    assert_eq!(success.roots.as_ref(), [external_word(1)]);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    assert_eq!(panic_payload_drops.load(Ordering::SeqCst), 0);
    assert_eq!(saves.load(Ordering::SeqCst), 0);
    assert_eq!(test_lifecycle().deallocations, 1);
    assert_eq!(test_lifecycle().initialized_records_dropped, 2);
    assert!(success.owner.owner_identity().is_ok());
    success.owner.close();

    for terminal in [
        TerminalReason::Close,
        TerminalReason::Drop,
        TerminalReason::Exhaustion,
    ] {
        let panic_payload_drops = Arc::new(AtomicUsize::new(0));
        let (payload, saves, drops) = tracked_magic_payload(Some(Arc::clone(&panic_payload_drops)));
        let owner = RegionSetOwner::build(
            &domain.lease,
            magic_only_input(domain.vm.mint_ref_words(&[96]).unwrap(), payload, 1),
        )
        .unwrap();
        reset_test_lifecycle();
        match terminal {
            TerminalReason::Close => owner.close(),
            TerminalReason::Drop => drop(owner),
            TerminalReason::Exhaustion => owner.terminalize_exhausted(),
        }
        let lifecycle = test_lifecycle();
        assert_eq!(lifecycle.deallocations, 1);
        assert_eq!(lifecycle.initialized_records_dropped, 1);
        assert_eq!(
            (
                lifecycle.close_terminalizations,
                lifecycle.drop_terminalizations,
                lifecycle.exhaustion_terminalizations,
            ),
            match terminal {
                TerminalReason::Close => (1, 0, 0),
                TerminalReason::Drop => (0, 1, 0),
                TerminalReason::Exhaustion => (0, 0, 1),
            }
        );
        assert_eq!(saves.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert_eq!(panic_payload_drops.load(Ordering::SeqCst), 0);
    }

    let (payload, saves, drops) = tracked_magic_payload(None);
    let owner = RegionSetOwner::build(
        &domain.lease,
        magic_only_input(domain.vm.mint_ref_words(&[97]).unwrap(), payload, 1),
    )
    .unwrap();
    std::thread::spawn(move || owner.close()).join().unwrap();
    assert_eq!(saves.load(Ordering::SeqCst), 0);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

#[test]
fn b5_resource_owner_has_exact_layout_identity_and_explicit_close_separation() {
    let domain = Domain::new();
    let (resource_ref, close_calls, drops) = resource_fixture(None);
    let alias = resource_ref.clone();
    let reserved_slot_only = FreshB5Input {
        young: FreshDirectInput::empty(),
        old: FreshDirectInput::empty(),
        resident_descriptors: Box::new([]),
        hamt_descriptors: Box::new([]),
        descriptor_capacity: 1,
    };
    let reserved_plan = B5LayoutPlan::prepare(&reserved_slot_only).unwrap();
    let resource_input = resource_only_input(resource_ref, 1);
    let resource_plan = B5LayoutPlan::prepare(&resource_input).unwrap();
    let (second_resource, _, second_drops) = resource_fixture(None);
    let two_resources = FreshB5Input {
        young: FreshDirectInput::empty(),
        old: FreshDirectInput::empty(),
        resident_descriptors: vec![
            Some(resource(alias.clone())),
            Some(resource(second_resource)),
        ]
        .into_boxed_slice(),
        hamt_descriptors: Box::new([]),
        descriptor_capacity: 2,
    };
    let two_plan = B5LayoutPlan::prepare(&two_resources).unwrap();
    assert_eq!(size_of::<ResidentResourceDescriptor>(), 32);
    assert_eq!(
        fresh_requested_bytes(&reserved_plan),
        fresh_requested_bytes(&resource_plan)
    );
    assert_eq!(
        fresh_requested_bytes(&two_plan) - fresh_requested_bytes(&resource_plan),
        size_of::<physical::ColdSlot>()
    );
    assert_eq!(two_plan.records[0].index, 0);
    assert_eq!(two_plan.records[1].index, 1);

    let owner = RegionSetOwner::build(&domain.lease, resource_input).unwrap();
    assert_eq!(
        owner.requested_bytes().unwrap(),
        physical_requested_bytes(&owner)
    );
    assert_eq!(alias.strong_count(), 3);
    let reference = owner
        .descriptor_reference(NonZeroU32::new(1).unwrap())
        .unwrap();
    assert_eq!(reference.kind, DescriptorRecordKind::ResidentResource);
    match owner.project_descriptor(reference).unwrap() {
        ResidentDescriptorView::Resource(descriptor) => {
            assert!(descriptor.resource.ptr_eq(&alias));
            assert!(!descriptor.resource.is_closed());
        }
        _ => panic!("the qualified resource slot must project its exact owner"),
    }
    let stale = DescriptorReference {
        generation: reference.generation.successor().unwrap(),
        ..reference
    };
    assert!(matches!(
        owner.project_descriptor(stale),
        Err(B5ProjectionRejection::SlotGenerationMismatch { .. })
    ));
    let wrong_kind = DescriptorReference {
        kind: DescriptorRecordKind::ResidentPort,
        ..reference
    };
    assert!(matches!(
        owner.project_descriptor(wrong_kind),
        Err(B5ProjectionRejection::RecordKindMismatch { .. })
    ));

    owner.close();
    assert_eq!(alias.strong_count(), 2);
    assert_eq!(close_calls.load(Ordering::SeqCst), 0);
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    drop(two_resources);
    assert_eq!(alias.strong_count(), 1);
    assert_eq!(second_drops.load(Ordering::SeqCst), 1);
    alias.close();
    assert_eq!(close_calls.load(Ordering::SeqCst), 1);
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    drop(alias);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

#[test]
fn b5_resource_preallocation_failures_contain_sole_hostile_owner() {
    let domain = Domain::new();
    for rejection in [
        B5BuildRejection::ColdLengthExceedsCapacity {
            len: 1,
            capacity: 0,
        },
        B5BuildRejection::Injected(BuildFaultPoint::BeforeAllocation),
    ] {
        let panic_payload_drops = Arc::new(AtomicUsize::new(0));
        let (resource_ref, close_calls, drops) =
            resource_fixture(Some(Arc::clone(&panic_payload_drops)));
        reset_test_lifecycle();
        let result = match rejection {
            B5BuildRejection::Injected(BuildFaultPoint::BeforeAllocation) => {
                RegionSetOwner::build_with_fault(
                    &domain.lease,
                    resource_only_input(resource_ref, 1),
                    BuildFaultPoint::BeforeAllocation,
                )
            }
            B5BuildRejection::ColdLengthExceedsCapacity { .. } => {
                RegionSetOwner::build(&domain.lease, resource_only_input(resource_ref, 0))
            }
            _ => unreachable!("the fixture has two exact preallocation terminals"),
        };
        let observed = result.err().expect("the selected terminal rejects");
        assert_eq!(format!("{observed:?}"), format!("{rejection:?}"));
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert_eq!(panic_payload_drops.load(Ordering::SeqCst), 0);
        assert_eq!(close_calls.load(Ordering::SeqCst), 0);
        let lifecycle = test_lifecycle();
        assert_eq!(lifecycle.allocations, 0);
        assert_eq!(lifecycle.deallocations, 0);
        assert_eq!(lifecycle.contained_resource_retirement_incidents, 1);
    }

    let closing_domain = Domain::new();
    closing_domain.owner.begin_close();
    let panic_payload_drops = Arc::new(AtomicUsize::new(0));
    let (resource_ref, close_calls, drops) =
        resource_fixture(Some(Arc::clone(&panic_payload_drops)));
    reset_test_lifecycle();
    let rejection =
        RegionSetOwner::build(&closing_domain.lease, resource_only_input(resource_ref, 1))
            .err()
            .expect("a closing domain rejects after planning and before allocation");
    assert!(matches!(
        rejection,
        B5BuildRejection::TermDomain(TermDomainClockRejection::Closing)
    ));
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    assert_eq!(panic_payload_drops.load(Ordering::SeqCst), 0);
    assert_eq!(close_calls.load(Ordering::SeqCst), 0);
    let lifecycle = test_lifecycle();
    assert_eq!(lifecycle.allocation_attempts, 0);
    assert_eq!(lifecycle.allocations, 0);
    assert_eq!(lifecycle.deallocations, 0);
    assert_eq!(lifecycle.contained_resource_retirement_incidents, 1);
}

#[test]
fn b5_resource_build_faults_preserve_exact_alias_and_retire_the_draft() {
    let domain = Domain::new();
    for fault in [
        BuildFaultPoint::AfterDescriptorRecord(1),
        BuildFaultPoint::AfterDescriptorSlot(1),
        BuildFaultPoint::BeforePublication,
        BuildFaultPoint::CorruptLayoutControlBeforeValidation,
        BuildFaultPoint::CorruptSlotControlBeforeValidation,
    ] {
        let (resource_ref, close_calls, drops) = resource_fixture(None);
        let alias = resource_ref.clone();
        reset_test_lifecycle();
        let rejection = RegionSetOwner::build_with_fault(
            &domain.lease,
            resource_only_input(resource_ref, 1),
            fault,
        )
        .err()
        .expect("the postallocation fault cannot publish a resource owner");
        match fault {
            BuildFaultPoint::AfterDescriptorRecord(1)
            | BuildFaultPoint::AfterDescriptorSlot(1)
            | BuildFaultPoint::BeforePublication => {
                assert!(matches!(rejection, B5BuildRejection::Injected(actual) if actual == fault));
            }
            BuildFaultPoint::CorruptLayoutControlBeforeValidation => assert!(matches!(
                rejection,
                B5BuildRejection::InvalidAllocationLayout
            )),
            BuildFaultPoint::CorruptSlotControlBeforeValidation => assert!(matches!(
                rejection,
                B5BuildRejection::InvalidAllocationLayout
            )),
            _ => unreachable!("the fixture selects exact postallocation faults"),
        }
        assert_eq!(alias.type_name(), "dreamvm_term::tests::B5Resource");
        assert!(!alias.is_closed());
        assert_eq!(alias.strong_count(), 1);
        assert_eq!(close_calls.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        let lifecycle = test_lifecycle();
        assert_eq!(lifecycle.allocations, 1);
        assert_eq!(lifecycle.deallocations, 1);
        assert_eq!(lifecycle.initialized_records_dropped, 1);
        assert_eq!(lifecycle.contained_resource_retirement_incidents, 0);
        drop(alias);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    for fault in [
        BuildFaultPoint::AfterDescriptorRecord(1),
        BuildFaultPoint::AfterDescriptorSlot(1),
        BuildFaultPoint::BeforePublication,
    ] {
        let panic_payload_drops = Arc::new(AtomicUsize::new(0));
        let (resource_ref, close_calls, drops) =
            resource_fixture(Some(Arc::clone(&panic_payload_drops)));
        reset_test_lifecycle();
        let rejection = RegionSetOwner::build_with_fault(
            &domain.lease,
            resource_only_input(resource_ref, 1),
            fault,
        )
        .err()
        .expect("a hostile sole resource cannot replace the typed build cause");
        assert!(matches!(rejection, B5BuildRejection::Injected(actual) if actual == fault));
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert_eq!(panic_payload_drops.load(Ordering::SeqCst), 0);
        assert_eq!(close_calls.load(Ordering::SeqCst), 0);
        let lifecycle = test_lifecycle();
        assert_eq!(lifecycle.allocations, 1);
        assert_eq!(lifecycle.deallocations, 1);
        assert_eq!(lifecycle.initialized_records_dropped, 0);
        assert_eq!(lifecycle.draft_descriptor_retirement_incidents, 1);
    }
    for fault in [
        BuildFaultPoint::AfterHeader,
        BuildFaultPoint::AfterDescriptor,
    ] {
        let panic_payload_drops = Arc::new(AtomicUsize::new(0));
        let (resource_ref, close_calls, drops) =
            resource_fixture(Some(Arc::clone(&panic_payload_drops)));
        reset_test_lifecycle();
        let rejection = RegionSetOwner::build_with_fault(
            &domain.lease,
            resource_only_input(resource_ref, 1),
            fault,
        )
        .err()
        .expect("a hostile pre-record owner cannot replace the typed build cause");
        assert!(matches!(rejection, B5BuildRejection::Injected(actual) if actual == fault));
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert_eq!(panic_payload_drops.load(Ordering::SeqCst), 0);
        assert_eq!(close_calls.load(Ordering::SeqCst), 0);
        let lifecycle = test_lifecycle();
        assert_eq!(lifecycle.allocations, 1);
        assert_eq!(lifecycle.deallocations, 1);
        assert_eq!(lifecycle.initialized_records_dropped, 0);
        assert_eq!(lifecycle.contained_resource_retirement_incidents, 1);
        assert_eq!(lifecycle.draft_descriptor_retirement_incidents, 0);
    }
}

#[test]
fn b5_resource_relocation_faults_preserve_source_identity_and_state() {
    let domain = Domain::new();
    for fault in [
        RelocationFaultPoint::AfterDescriptorPayloadClone(1),
        RelocationFaultPoint::AfterDescriptorRecord(1),
        RelocationFaultPoint::AfterDescriptorSlot(1),
        RelocationFaultPoint::BeforeSwap,
    ] {
        let (resource_ref, close_calls, drops) = resource_fixture(None);
        let alias = resource_ref.clone();
        let owner =
            RegionSetOwner::build(&domain.lease, resource_only_input(resource_ref, 1)).unwrap();
        let source = owner
            .descriptor_reference(NonZeroU32::new(1).unwrap())
            .unwrap();
        let roots = vec![external_word(1)].into_boxed_slice();
        reset_test_lifecycle();
        let failure = owner
            .grow_stopped_with_fault(
                roots,
                B5Growth {
                    young_capacity: 1,
                    old_capacity: 1,
                    cold_capacity: 2,
                },
                fault,
            )
            .err()
            .expect("the selected resource relocation boundary rejects");
        assert!(matches!(
            failure.rejection,
            B5RelocationRejection::Injected(actual) if actual == fault
        ));
        assert_eq!(failure.roots.as_ref(), [external_word(1)]);
        match failure.owner.project_descriptor(source).unwrap() {
            ResidentDescriptorView::Resource(descriptor) => {
                assert!(descriptor.resource.ptr_eq(&alias));
                assert_eq!(descriptor.resource.type_name(), alias.type_name());
                assert!(!descriptor.resource.is_closed());
            }
            _ => panic!("a relocation failure preserves the source resource"),
        }
        assert_eq!(alias.strong_count(), 2);
        assert_eq!(close_calls.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        assert_eq!(test_lifecycle().relocation_commits, 0);
        failure.owner.close();
        assert_eq!(alias.strong_count(), 1);
        drop(alias);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn b5_miri_resource_grow_collect_and_receiver_loss_preserve_exact_arc() {
    let domain = Domain::new();
    let (resource_ref, close_calls, drops) = resource_fixture(None);
    let alias = resource_ref.clone();
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(big_int(ResidentBigIntSign::Positive, &[5])),
                Some(resource(resource_ref)),
            ]
            .into_boxed_slice(),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 2,
        },
    )
    .unwrap();
    let source = owner
        .descriptor_reference(NonZeroU32::new(2).unwrap())
        .unwrap();
    let roots = vec![external_word(2), external_word(2)].into_boxed_slice();
    let grown = owner
        .grow_stopped(
            roots,
            B5Growth {
                young_capacity: 1,
                old_capacity: 1,
                cold_capacity: 3,
            },
        )
        .ok()
        .expect("the leaf resource owner grows without changing identity");
    assert_eq!(grown.retirement_incident, None);
    assert_eq!(grown.roots.as_ref(), [external_word(2), external_word(2)]);
    assert!(matches!(
        grown.owner.project_descriptor(source),
        Err(B5ProjectionRejection::ScopeEpochMismatch { .. })
    ));
    let grown_reference = grown
        .owner
        .descriptor_reference(NonZeroU32::new(2).unwrap())
        .unwrap();
    match grown.owner.project_descriptor(grown_reference).unwrap() {
        ResidentDescriptorView::Resource(descriptor) => {
            assert!(descriptor.resource.ptr_eq(&alias));
        }
        _ => panic!("growth preserves the exact resource descriptor"),
    }
    assert_eq!(alias.strong_count(), 2);

    let collected = grown
        .owner
        .collect_stopped(grown.roots)
        .ok()
        .expect("the aliased resource root collects into one fresh slot");
    assert_eq!(collected.retirement_incident, None);
    assert_eq!(collected.report.reachable_descriptors, 1);
    assert_eq!(
        collected.roots.as_ref(),
        [external_word(1), external_word(1)]
    );
    let fresh = collected
        .owner
        .descriptor_reference(NonZeroU32::new(1).unwrap())
        .unwrap();
    assert_eq!(
        fresh.generation,
        DescriptorSlotGeneration::INITIAL.successor().unwrap()
    );
    match collected.owner.project_descriptor(fresh).unwrap() {
        ResidentDescriptorView::Resource(descriptor) => {
            assert!(descriptor.resource.ptr_eq(&alias));
        }
        _ => panic!("collection preserves the exact resource descriptor"),
    }
    let stale_slot = DescriptorReference {
        scope_epoch: fresh.scope_epoch,
        ..source
    };
    assert!(matches!(
        collected.owner.project_descriptor(stale_slot),
        Err(B5ProjectionRejection::SlotGenerationMismatch { .. })
            | Err(B5ProjectionRejection::SlotOutOfBounds)
    ));
    drop(collected.owner);
    assert_eq!(alias.strong_count(), 1);
    assert_eq!(close_calls.load(Ordering::SeqCst), 0);
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    drop(alias);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

#[test]
fn b5_resource_closed_state_survives_growth_and_collection_without_reclose() {
    let domain = Domain::new();
    let (resource_ref, close_calls, drops) = resource_fixture(None);
    resource_ref.close();
    assert!(resource_ref.is_closed());
    assert_eq!(close_calls.load(Ordering::SeqCst), 1);
    let alias = resource_ref.clone();
    let owner = RegionSetOwner::build(&domain.lease, resource_only_input(resource_ref, 1)).unwrap();
    let initial = owner
        .descriptor_reference(NonZeroU32::new(1).unwrap())
        .unwrap();
    match owner.project_descriptor(initial).unwrap() {
        ResidentDescriptorView::Resource(descriptor) => {
            assert!(descriptor.resource.ptr_eq(&alias));
            assert_eq!(descriptor.resource.type_name(), alias.type_name());
            assert!(descriptor.resource.is_closed());
        }
        _ => panic!("the built resource retains closed state"),
    }
    let grown = owner
        .grow_stopped(
            vec![external_word(1)].into_boxed_slice(),
            B5Growth {
                young_capacity: 1,
                old_capacity: 1,
                cold_capacity: 2,
            },
        )
        .ok()
        .expect("a closed opaque resource remains relocatable");
    assert!(matches!(
        grown.owner.project_descriptor(initial),
        Err(B5ProjectionRejection::ScopeEpochMismatch { .. })
    ));
    let grown_reference = grown
        .owner
        .descriptor_reference(NonZeroU32::new(1).unwrap())
        .unwrap();
    match grown.owner.project_descriptor(grown_reference).unwrap() {
        ResidentDescriptorView::Resource(descriptor) => {
            assert!(descriptor.resource.ptr_eq(&alias));
            assert_eq!(descriptor.resource.type_name(), alias.type_name());
            assert!(descriptor.resource.is_closed());
        }
        _ => panic!("the grown resource retains closed state"),
    }
    let collected = grown
        .owner
        .collect_stopped(grown.roots)
        .ok()
        .expect("a closed opaque resource remains collectible");
    let reference = collected
        .owner
        .descriptor_reference(NonZeroU32::new(1).unwrap())
        .unwrap();
    match collected.owner.project_descriptor(reference).unwrap() {
        ResidentDescriptorView::Resource(descriptor) => {
            assert!(descriptor.resource.ptr_eq(&alias));
            assert_eq!(descriptor.resource.type_name(), alias.type_name());
            assert!(descriptor.resource.is_closed());
        }
        _ => panic!("closed state remains on the exact ResourceRef allocation"),
    }
    assert_eq!(close_calls.load(Ordering::SeqCst), 1);
    collected.owner.close();
    assert_eq!(close_calls.load(Ordering::SeqCst), 1);
    assert_eq!(alias.strong_count(), 1);
    drop(alias);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

#[test]
fn b5_resource_terminals_and_cross_thread_close_release_once_without_close() {
    let domain = Domain::new();
    for terminal in [
        TerminalReason::Close,
        TerminalReason::Drop,
        TerminalReason::Exhaustion,
    ] {
        let (resource_ref, close_calls, drops) = resource_fixture(None);
        reset_test_lifecycle();
        let owner =
            RegionSetOwner::build(&domain.lease, resource_only_input(resource_ref, 1)).unwrap();
        match terminal {
            TerminalReason::Close => owner.close(),
            TerminalReason::Drop => drop(owner),
            TerminalReason::Exhaustion => owner.terminalize_exhausted(),
        }
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert_eq!(close_calls.load(Ordering::SeqCst), 0);
        let snapshot = test_lifecycle();
        assert_eq!(snapshot.deallocations, 1);
        assert_eq!(snapshot.initialized_records_dropped, 1);
        assert_eq!(
            (
                snapshot.close_terminalizations,
                snapshot.drop_terminalizations,
                snapshot.exhaustion_terminalizations,
            ),
            match terminal {
                TerminalReason::Close => (1, 0, 0),
                TerminalReason::Drop => (0, 1, 0),
                TerminalReason::Exhaustion => (0, 0, 1),
            }
        );
    }

    let (resource_ref, close_calls, drops) = resource_fixture(None);
    let owner = RegionSetOwner::build(&domain.lease, resource_only_input(resource_ref, 1)).unwrap();
    std::thread::spawn(move || owner.close()).join().unwrap();
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    assert_eq!(close_calls.load(Ordering::SeqCst), 0);
}

#[test]
fn b5_resource_unreachable_retirement_contains_hostile_final_drop() {
    let domain = Domain::new();
    let panic_payload_drops = Arc::new(AtomicUsize::new(0));
    let (resource_ref, close_calls, drops) =
        resource_fixture(Some(Arc::clone(&panic_payload_drops)));
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(resource(resource_ref)),
                Some(big_int(ResidentBigIntSign::Positive, &[17])),
            ]
            .into_boxed_slice(),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 3,
        },
    )
    .unwrap();
    reset_test_lifecycle();
    let success = owner
        .collect_stopped(vec![external_word(2)].into_boxed_slice())
        .ok()
        .expect("a hostile unreachable resource cannot prevent collection");
    assert_eq!(
        success.retirement_incident,
        Some(B5RetirementIncident::Descriptor(0))
    );
    assert_eq!(success.roots.as_ref(), [external_word(1)]);
    assert_eq!(success.report.reachable_descriptors, 1);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    assert_eq!(panic_payload_drops.load(Ordering::SeqCst), 0);
    assert_eq!(close_calls.load(Ordering::SeqCst), 0);
    assert_eq!(test_lifecycle().deallocations, 1);
    success.owner.close();
    assert_eq!(test_lifecycle().deallocations, 2);
}

#[test]
fn b5_hamt_input_validation_precedes_clocks_allocation_and_publication() {
    let domain = Domain::new();
    let store = persistent_store(&domain);
    let original_clock = domain.lease.lifecycle_snapshot();

    let mut out_of_bounds = hamt_only_input(&store, 1, 1);
    out_of_bounds.hamt_descriptors[0].slot_index = 1;
    reset_test_lifecycle();
    assert!(matches!(
        RegionSetOwner::build(&domain.lease, out_of_bounds)
            .err()
            .unwrap(),
        B5BuildRejection::HamtDescriptorSlotOutOfBounds {
            slot_index: 1,
            descriptor_len: 1,
        }
    ));
    assert_eq!(Arc::strong_count(&store), 1);
    assert_eq!(domain.lease.lifecycle_snapshot(), original_clock);
    assert_eq!(test_lifecycle().allocation_attempts, 0);

    let fragments = HamtFragmentDomain::new(&domain.vm);
    let binary = fragments.leased_binary_root(
        BinaryStorage::ordinary(Arc::from(vec![0x3c; 65])),
        ObjectKind::Binary,
        520,
        0,
    );
    let binary_store = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domain.vm.clone(),
            vec![(binary, persistent_small(1))],
        )
        .unwrap(),
    );
    reset_test_lifecycle();
    arm_persistent_map_fault(PersistentMapFault::BeforeExternalLeaseObservation);
    assert!(matches!(
        RegionSetOwner::build(&domain.lease, hamt_only_input(&binary_store, 1, 1))
            .err()
            .unwrap(),
        B5BuildRejection::PersistentMapStore {
            one_based_slot: 1,
            error: PersistentMapRejection::FaultInjected(
                PersistentMapFault::BeforeExternalLeaseObservation
            ),
        }
    ));
    assert_eq!(Arc::strong_count(&binary_store), 1);
    assert_eq!(domain.lease.lifecycle_snapshot(), original_clock);
    assert_eq!(test_lifecycle().allocation_attempts, 0);

    let mut duplicate = hamt_only_input(&store, 2, 2);
    duplicate.hamt_descriptors[1].slot_index = 0;
    reset_test_lifecycle();
    assert!(matches!(
        RegionSetOwner::build(&domain.lease, duplicate)
            .err()
            .unwrap(),
        B5BuildRejection::HamtDescriptorSlotsNotStrictlyIncreasing {
            previous_slot_index: 0,
            slot_index: 0,
        }
    ));
    assert_eq!(Arc::strong_count(&store), 1);
    assert_eq!(domain.lease.lifecycle_snapshot(), original_clock);
    assert_eq!(test_lifecycle().allocation_attempts, 0);

    let mut missing = hamt_only_input(&store, 1, 1);
    missing.hamt_descriptors[0].descriptor = None;
    reset_test_lifecycle();
    assert!(matches!(
        RegionSetOwner::build(&domain.lease, missing).err().unwrap(),
        B5BuildRejection::MissingHamtDescriptor { slot_index: 0 }
    ));
    assert_eq!(Arc::strong_count(&store), 1);
    assert_eq!(domain.lease.lifecycle_snapshot(), original_clock);
    assert_eq!(test_lifecycle().allocation_attempts, 0);

    let foreign_domain = Domain::new();
    let foreign_store = persistent_store(&foreign_domain);
    reset_test_lifecycle();
    assert!(matches!(
        RegionSetOwner::build(&domain.lease, hamt_only_input(&foreign_store, 1, 1))
            .err()
            .unwrap(),
        B5BuildRejection::ForeignPersistentMapStore { one_based_slot: 1 }
    ));
    assert_eq!(Arc::strong_count(&foreign_store), 1);
    assert_eq!(domain.lease.lifecycle_snapshot(), original_clock);
    assert_eq!(test_lifecycle().allocation_attempts, 0);
}

#[test]
fn b5_hamt_descriptor_layout_projection_accounting_and_zero_lease_scan_are_exact() {
    fn assert_send_sync<T: Send + Sync>() {}

    assert_send_sync::<HamtDescriptor>();
    assert_eq!(size_of::<HamtDescriptor>(), 40);
    assert_eq!(align_of::<HamtDescriptor>(), 8);

    let domain = Domain::new();
    let store = persistent_store(&domain);
    let expected_census = store.external_lease_census().unwrap();
    let expected_store_observation = expected_census.physical;
    let expected_census_scratch = expected_census.scratch;
    let expected_origins = ResidentMapOriginOverlay::empty().observe().unwrap();
    let input = hamt_only_input(&store, 2, 4);
    let plan = B5LayoutPlan::prepare(&input).unwrap();
    assert_eq!(plan.records.len(), 2);
    assert!(
        plan.records
            .iter()
            .all(|record| record.kind == DescriptorRecordKind::HamtMap)
    );
    assert_eq!(plan.records[0].index, 0);
    assert_eq!(plan.records[1].index, 1);

    let owner = RegionSetOwner::build(&domain.lease, input).unwrap();
    assert_eq!(
        owner.requested_bytes().unwrap(),
        fresh_requested_bytes(&plan)
    );
    assert_eq!(Arc::strong_count(&store), 7);
    let first = owner
        .descriptor_reference(NonZeroU32::new(1).unwrap())
        .unwrap();
    let second = owner
        .descriptor_reference(NonZeroU32::new(2).unwrap())
        .unwrap();
    assert_eq!(first.kind, DescriptorRecordKind::HamtMap);
    assert_eq!(second.kind, DescriptorRecordKind::HamtMap);
    assert!(matches!(
        owner.project_descriptor(first),
        Err(
            B5ProjectionRejection::DetachedDescriptorRequiresTypedProjection {
                kind: DescriptorRecordKind::HamtMap,
            }
        )
    ));

    for reference in [first, second] {
        let descriptor = owner.project_hamt_descriptor(reference).unwrap();
        assert!(Arc::ptr_eq(&descriptor.store, &store));
        assert_eq!(
            descriptor.observe().unwrap(),
            HamtDescriptorObservation {
                descriptor_record_bytes: 40,
                binary_lease_generation: BinaryLeaseGeneration::Young,
                store_arc_edges: 1,
                semantic_forest_arc_edges: 1,
                semantic_plan_arc_edges: 0,
                semantic_store_arc_edges: 2,
                store_allocations: 1,
                known_store_payload_bytes: size_of::<PersistentMapStore>(),
                known_semantic_payload_bytes: descriptor
                    .detached_semantic()
                    .unwrap()
                    .0
                    .retained_known_payload_bytes(),
                origins: expected_origins,
                arc_header_bytes_unavailable: true,
                allocator_header_bytes_unavailable: true,
                rss_unavailable: true,
                store: expected_store_observation,
                binary_leases: PersistentMapExternalLeaseObservation::default(),
                binary_lease_census_scratch: expected_census_scratch,
            }
        );
    }
    assert_eq!(
        owner
            .scan_binary_vheap(&[external_word(1), external_word(2), external_word(1)])
            .unwrap(),
        B5BinaryVHeapScan::default()
    );

    let stale = DescriptorReference {
        generation: first.generation.successor().unwrap(),
        ..first
    };
    assert!(matches!(
        owner.project_hamt_descriptor(stale),
        Err(B5ProjectionRejection::SlotGenerationMismatch { .. })
    ));
    let wrong_kind = DescriptorReference {
        kind: DescriptorRecordKind::ResidentFlatMap,
        ..first
    };
    assert!(matches!(
        owner.project_hamt_descriptor(wrong_kind),
        Err(B5ProjectionRejection::RecordKindMismatch { .. })
    ));

    let foreign_owner =
        RegionSetOwner::build(&domain.lease, hamt_only_input(&store, 1, 1)).unwrap();
    assert!(matches!(
        foreign_owner.project_hamt_descriptor(first),
        Err(B5ProjectionRejection::OwnerGenerationMismatch { .. })
    ));
    let foreign_reference = foreign_owner
        .descriptor_reference(NonZeroU32::new(1).unwrap())
        .unwrap();
    let wrong_scope = DescriptorReference {
        scope_epoch: foreign_reference.scope_epoch,
        ..first
    };
    assert!(matches!(
        owner.project_hamt_descriptor(wrong_scope),
        Err(B5ProjectionRejection::ScopeEpochMismatch { .. })
    ));
    foreign_owner.close();
    assert_eq!(Arc::strong_count(&store), 7);
    owner.close();
    assert_eq!(Arc::strong_count(&store), 1);
}

#[test]
fn hybrid_hamt_observation_covers_overlay_topology_and_resident_content() {
    struct TokenSemantics;

    impl KeySemantics<ResidentMapOriginToken> for TokenSemantics {
        type Error = core::convert::Infallible;
        type Workspace = ();

        fn strict_eq(
            &self,
            left: &ResidentMapOriginToken,
            right: &ResidentMapOriginToken,
            (): &mut (),
        ) -> Result<bool, Self::Error> {
            Ok(left == right)
        }

        fn compare(
            &self,
            left: &ResidentMapOriginToken,
            right: &ResidentMapOriginToken,
            (): &mut (),
        ) -> Result<core::cmp::Ordering, Self::Error> {
            Ok(left.word.raw().cmp(&right.word.raw()))
        }
    }

    struct TokenIdentity;

    impl ValueIdentity<ResidentMapOriginToken> for TokenIdentity {
        fn identical(
            &self,
            stored: &ResidentMapOriginToken,
            incoming: &ResidentMapOriginToken,
        ) -> bool {
            stored == incoming
        }
    }

    fn token(slot: u32, offset: u64) -> ResidentMapOriginToken {
        ResidentMapOriginToken {
            word: ExecutionWord::external(ExternalKind::Boxed, slot, offset).unwrap(),
            generation: DescriptorSlotGeneration::INITIAL,
        }
    }

    let key = token(1, ResidentMapOriginDescriptor::KEY_OFFSET);
    let first_value = token(1, ResidentMapOriginDescriptor::VALUE_OFFSET);
    let first = match ResidentMapOriginOverlay::empty().map.insert(
        MapKeyHash64::from_raw(7),
        key,
        first_value,
        InsertPolicy::Put,
        &TokenSemantics,
        &mut (),
        &TokenIdentity,
    ) {
        Ok(mutation) => mutation.map,
        Err(_) => panic!("first resident overlay entry must insert"),
    };
    let first = ResidentMapOriginOverlay::hybrid_for_test(first);
    let first_observation = first.observe().unwrap();
    assert_eq!(first_observation.logical_entries, 1);
    assert_eq!(first_observation.head_allocations, 1);
    assert_eq!(first_observation.bitmap_allocations, 0);
    assert_eq!(first_observation.collision_allocations, 0);
    assert_eq!(first_observation.entry_allocations, 1);
    assert_eq!(first_observation.known_allocations, 5);
    assert_eq!(first_observation.resident_roots, 2);
    assert!(first_observation.known_payload_bytes > size_of::<ResidentMapOriginOverlay>());

    let second = match first.map.insert(
        MapKeyHash64::from_raw(7),
        token(1, ResidentMapOriginDescriptor::KEY_OFFSET),
        token(2, ResidentMapOriginDescriptor::VALUE_OFFSET),
        InsertPolicy::Put,
        &TokenSemantics,
        &mut (),
        &TokenIdentity,
    ) {
        Ok(mutation) => mutation.map,
        Err(_) => panic!("resident overlay value replacement must insert"),
    };
    let second = ResidentMapOriginOverlay::hybrid_for_test(second);
    let second_observation = second.observe().unwrap();
    assert_eq!(second_observation.logical_entries, 1);
    assert_ne!(
        first_observation.content_fingerprint,
        second_observation.content_fingerprint
    );

    let domain = Domain::new();
    let store = persistent_store(&domain);
    let forest = Arc::new(PersistentSemanticForest::from_store(Arc::clone(&store)).unwrap());
    let plan = Arc::clone(forest.semantic_plan());
    let first_descriptor = HamtDescriptor::relocated(
        Arc::clone(&store),
        HamtSemanticAuthority::Hybrid {
            plan: Arc::clone(&plan),
        },
        Arc::new(first),
        BinaryLeaseGeneration::Young,
    );
    let second_descriptor = HamtDescriptor::relocated(
        store,
        HamtSemanticAuthority::Hybrid { plan },
        Arc::new(second),
        BinaryLeaseGeneration::Young,
    );
    assert_ne!(
        first_descriptor.observe().unwrap(),
        second_descriptor.observe().unwrap()
    );
}

#[test]
fn b5_hamt_descriptor_nonzero_store_lease_observation_scans_by_generation() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let binary = fragments.leased_binary_root(
        BinaryStorage::ordinary(Arc::from(vec![0xa5; 65])),
        ObjectKind::Binary,
        520,
        0,
    );
    let store = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domain.vm.clone(),
            vec![(binary, persistent_small(1))],
        )
        .unwrap(),
    );
    let input = FreshB5Input {
        young: FreshDirectInput::empty(),
        old: FreshDirectInput::empty(),
        resident_descriptors: Box::new([]),
        hamt_descriptors: vec![
            hamt_descriptor_for_store_generation(&store, 0, BinaryLeaseGeneration::Young),
            hamt_descriptor_for_store_generation(&store, 1, BinaryLeaseGeneration::Old),
        ]
        .into_boxed_slice(),
        descriptor_capacity: 3,
    };
    let owner = RegionSetOwner::build(&domain.lease, input).unwrap();
    let roots = vec![external_word(1), external_word(2), external_word(1)].into_boxed_slice();
    let scan = owner
        .scan_binary_vheap(&roots)
        .expect("HAMT Store leases must fold into the owner-local generation");
    assert_eq!(scan.young_words, 65 / BEAM_WORD_BYTES);
    assert_eq!(scan.young_leases, 1);
    assert_eq!(scan.old_words, 65 / BEAM_WORD_BYTES);
    assert_eq!(scan.old_leases, 1);
    assert_eq!(
        owner
            .scan_binary_vheap(&[external_word(1), external_word(1)])
            .unwrap(),
        B5BinaryVHeapScan {
            young_words: 65 / BEAM_WORD_BYTES,
            young_leases: 1,
            old_words: 0,
            old_leases: 0,
        }
    );

    let grown = match owner.grow_stopped(
        roots,
        B5Growth {
            young_capacity: 0,
            old_capacity: 0,
            cold_capacity: 4,
        },
    ) {
        Ok(grown) => grown,
        Err(failure) => panic!(
            "mixed-generation HAMT descriptors relocate: {:?}",
            failure.rejection
        ),
    };
    assert_eq!(grown.owner.scan_binary_vheap(&grown.roots).unwrap(), scan);
    let collected = grown
        .owner
        .collect_stopped(grown.roots)
        .ok()
        .expect("mixed-generation HAMT descriptors collect");
    assert_eq!(
        collected.owner.scan_binary_vheap(&collected.roots).unwrap(),
        scan
    );
    assert_eq!(
        collected
            .owner
            .project_hamt_descriptor(
                collected
                    .owner
                    .descriptor_reference(NonZeroU32::new(2).unwrap())
                    .unwrap(),
            )
            .unwrap()
            .generation,
        BinaryLeaseGeneration::Old
    );
    collected.owner.close();
}

#[test]
fn persistent_map_pair_import_builds_fragment_and_nested_roles_atomically() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let (fragment_key, fragment_probe) = fragments.tuple_root(&[66]);
    let nested_store = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domain.vm.clone(),
            vec![(persistent_small(7), persistent_small(8))],
        )
        .unwrap(),
    );
    let nested_value = PersistentRoot::from_nested_store_edge(
        PersistentNestedStoreEdge::from_shared(Arc::clone(&nested_store)),
    );
    let outer_store = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domain.vm.clone(),
            vec![(fragment_key, nested_value)],
        )
        .unwrap(),
    );
    let mut owner =
        RegionSetOwner::build(&domain.lease, hamt_only_input(&outer_store, 1, 4)).unwrap();
    let commit = owner
        .install_persistent_map_snapshot_step(
            &domain.lease,
            Box::new([external_word(1), ExecutionWord::nil()]),
            0,
            1,
            RegionSetPersistentMapSnapshotCheckpoint::initial(),
            RegionSetPersistentMapSnapshotDirection::Forward,
            RegionSetPersistentMapSnapshotRole::Association,
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 7,
                old_binary_words: 11,
            },
        )
        .unwrap();
    let RegionSetPersistentMapSnapshotStep::Advanced {
        commit,
        next_checkpoint: _,
        has_more,
    } = commit
    else {
        panic!("the sole ordered pair must build")
    };
    assert!(!has_more);
    assert_eq!(commit.constructed_objects, 2);
    assert_eq!(commit.constructed_words, 5);
    assert_eq!(commit.replacement_young_binary_words, 7);
    assert_eq!(commit.replacement_old_binary_words, 11);
    assert!(!commit.retirement_incident);
    assert_eq!(commit.rewritten_existing_roots.as_ref().unwrap().len(), 2);

    let mut tail = commit.exported_root;
    let mut tuple = ExecutionWord::nil();
    assert_eq!(
        owner
            .project_owner_list_cell_into(&mut tail, &mut tuple)
            .unwrap(),
        RegionSetResidentListCell::Cons
    );
    assert_eq!(tail, ExecutionWord::nil());
    owner
        .with_term_ref(&domain.lease, tuple, |term| {
            assert_eq!(term.tuple_arity().unwrap(), Some(2));
        })
        .unwrap();
    let mut key = ExecutionWord::nil();
    let mut value = ExecutionWord::nil();
    assert!(
        owner
            .project_owner_tuple_element_into(tuple, 0, &mut key)
            .unwrap()
    );
    assert!(
        owner
            .project_owner_tuple_element_into(tuple, 1, &mut value)
            .unwrap()
    );
    owner
        .with_term_ref(&domain.lease, key, |term| {
            assert_eq!(term.tuple_arity().unwrap(), Some(1));
        })
        .unwrap();
    // Copying chooses the logical small-map family rather than retaining the
    // source Store identity. Both nested fields are resident exact values.
    let ResidentDescriptorView::FlatMap(nested) = owner
        .project_descriptor(root_descriptor_reference(&owner, value))
        .unwrap()
    else {
        panic!("the copied one-pair nested map is resident FlatMap");
    };
    assert_eq!(nested.pair_count, 1);
    assert_eq!(
        nested.children.slots.as_ref(),
        [
            ExecutionWord::small(7).unwrap(),
            ExecutionWord::small(8).unwrap(),
        ]
    );
    assert!(fragment_probe.upgrade().is_some());
    owner.close();
    drop(outer_store);
    assert!(fragment_probe.upgrade().is_none());
}

#[test]
fn persistent_map_snapshot_roles_preserve_large_representation_order_and_exact_end() {
    let domain = Domain::new();
    let pairs = (0..65)
        .map(|ordinal| {
            let key = ((ordinal * 37) % 65) as i64;
            (persistent_small(key), persistent_small(key * 10))
        })
        .collect();
    let store =
        Arc::new(PersistentMapStore::from_hamt_pairs_last_wins(domain.vm.clone(), pairs).unwrap());
    let representation = store.representation_order_small_pairs();
    assert_eq!(representation.len(), 65);
    assert_ne!(
        representation
            .iter()
            .map(|(key, _)| *key)
            .collect::<Vec<_>>(),
        (0..65).collect::<Vec<_>>(),
        "the fixture must distinguish physical HAMT order from exact key order"
    );

    for (role, expected) in [
        (
            RegionSetPersistentMapSnapshotRole::Key,
            representation
                .iter()
                .map(|(key, _)| (*key, None))
                .collect::<Vec<_>>(),
        ),
        (
            RegionSetPersistentMapSnapshotRole::Value,
            representation
                .iter()
                .map(|(_, value)| (*value, None))
                .collect::<Vec<_>>(),
        ),
        (
            RegionSetPersistentMapSnapshotRole::Association,
            representation
                .iter()
                .map(|(key, value)| (*key, Some(*value)))
                .collect::<Vec<_>>(),
        ),
    ] {
        let mut owner =
            RegionSetOwner::build(&domain.lease, hamt_only_input(&store, 1, 8)).unwrap();
        let mut roots: Box<[ExecutionWord]> = Box::new([external_word(1), ExecutionWord::nil()]);
        let mut checkpoint = RegionSetPersistentMapSnapshotCheckpoint::initial();
        let mut appended = 0;
        for visited in 0..expected.len() {
            let step = owner
                .install_persistent_map_snapshot_step(
                    &domain.lease,
                    roots.clone(),
                    0,
                    1,
                    checkpoint,
                    RegionSetPersistentMapSnapshotDirection::Reverse,
                    role,
                    |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
                    RegionSetFragmentInstallVHeapBase {
                        young_binary_words: 0,
                        old_binary_words: 0,
                    },
                )
                .unwrap();
            let RegionSetPersistentMapSnapshotStep::Advanced {
                commit,
                next_checkpoint,
                has_more,
            } = step
            else {
                panic!("each in-range reverse checkpoint advances")
            };
            assert_eq!(has_more, visited + 1 < expected.len());
            checkpoint = next_checkpoint;
            if let Some(rewritten) = commit.rewritten_existing_roots {
                roots = rewritten;
            } else {
                appended += 1;
            }
            roots[1] = commit.exported_root;
        }
        assert_eq!(
            appended > 0,
            role != RegionSetPersistentMapSnapshotRole::Association,
            "inline key and value snapshots use reserved direct cons space"
        );

        let end = owner
            .install_persistent_map_snapshot_step(
                &domain.lease,
                roots.clone(),
                0,
                1,
                checkpoint,
                RegionSetPersistentMapSnapshotDirection::Reverse,
                role,
                |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
                RegionSetFragmentInstallVHeapBase {
                    young_binary_words: 0,
                    old_binary_words: 0,
                },
            )
            .unwrap();
        assert!(matches!(end, RegionSetPersistentMapSnapshotStep::End));

        let mut cursor = roots[1];
        let mut head = ExecutionWord::nil();
        for (first, second) in expected {
            assert_eq!(
                owner
                    .project_owner_list_cell_into(&mut cursor, &mut head)
                    .unwrap(),
                RegionSetResidentListCell::Cons
            );
            if let Some(second) = second {
                let mut key = ExecutionWord::nil();
                let mut value = ExecutionWord::nil();
                assert!(
                    owner
                        .project_owner_tuple_element_into(head, 0, &mut key)
                        .unwrap()
                );
                assert!(
                    owner
                        .project_owner_tuple_element_into(head, 1, &mut value)
                        .unwrap()
                );
                assert_eq!(key.decode().unwrap(), DecodedExecutionWord::Small(first));
                assert_eq!(value.decode().unwrap(), DecodedExecutionWord::Small(second));
            } else {
                assert_eq!(head.decode().unwrap(), DecodedExecutionWord::Small(first));
            }
        }
        assert_eq!(cursor, ExecutionWord::nil());
        owner.close();
    }
}

#[test]
fn persistent_map_pair_precommit_fault_preserves_owner_and_store_sources() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let (fragment_key, fragment_probe) = fragments.tuple_root(&[77]);
    let nested_store = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domain.vm.clone(),
            vec![(persistent_small(3), persistent_small(4))],
        )
        .unwrap(),
    );
    let nested_value = PersistentRoot::from_nested_store_edge(
        PersistentNestedStoreEdge::from_shared(Arc::clone(&nested_store)),
    );
    let outer_store = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domain.vm.clone(),
            vec![(fragment_key, nested_value)],
        )
        .unwrap(),
    );
    let mut owner =
        RegionSetOwner::build(&domain.lease, hamt_only_input(&outer_store, 1, 4)).unwrap();
    let owner_before = owner_projection_state(&owner);
    let outer_count = Arc::strong_count(&outer_store);
    let nested_count = Arc::strong_count(&nested_store);
    let failure = owner
        .install_persistent_map_snapshot_step_with_fault(
            &domain.lease,
            Box::new([external_word(1), ExecutionWord::nil()]),
            0,
            1,
            RegionSetPersistentMapSnapshotCheckpoint::initial(),
            RegionSetPersistentMapSnapshotDirection::Forward,
            RegionSetPersistentMapSnapshotRole::Association,
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 13,
                old_binary_words: 17,
            },
            FragmentHeapCopyFaultPoint::BeforeSwap,
        )
        .unwrap_err();
    assert!(matches!(
        failure.rejection,
        RegionSetPersistentMapPairRejection::InvalidSource
    ));
    assert!(!failure.retirement_incident);
    assert_eq!(owner_projection_state(&owner), owner_before);
    assert_eq!(Arc::strong_count(&outer_store), outer_count);
    assert_eq!(Arc::strong_count(&nested_store), nested_count);
    assert!(fragment_probe.upgrade().is_some());
    assert!(matches!(
        outer_store
            .prepare_representation_snapshot_import(
                PersistentMapSnapshotCheckpoint::Initial,
                PersistentMapSnapshotDirection::Forward,
                PersistentMapSnapshotRole::Association,
            )
            .unwrap(),
        PersistentMapSnapshotSelection::Selected { .. }
    ));
    owner.close();
    drop(outer_store);
    assert!(fragment_probe.upgrade().is_none());
}

#[test]
fn b5_hamt_descriptor_retires_once_for_close_drop_and_exhaustion() {
    let domain = Domain::new();
    let store = persistent_store(&domain);

    for terminal in [
        TerminalReason::Close,
        TerminalReason::Drop,
        TerminalReason::Exhaustion,
    ] {
        reset_test_lifecycle();
        let owner = RegionSetOwner::build(&domain.lease, hamt_only_input(&store, 1, 1)).unwrap();
        match terminal {
            TerminalReason::Close => owner.close(),
            TerminalReason::Drop => drop(owner),
            TerminalReason::Exhaustion => owner.terminalize_exhausted(),
        }
        assert_eq!(Arc::strong_count(&store), 1);
        let snapshot = test_lifecycle();
        assert_eq!(snapshot.allocations, 1);
        assert_eq!(snapshot.deallocations, 1);
        assert_eq!(snapshot.initialized_records_dropped, 1);
        assert_eq!(
            (
                snapshot.close_terminalizations,
                snapshot.drop_terminalizations,
                snapshot.exhaustion_terminalizations,
            ),
            match terminal {
                TerminalReason::Close => (1, 0, 0),
                TerminalReason::Drop => (0, 1, 0),
                TerminalReason::Exhaustion => (0, 0, 1),
            }
        );
    }
}

#[test]
fn b5_miri_hamt_alias_fault_commit_and_fragment_teardown_are_exact() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);

    for (fault, expected_drops) in [
        (BuildFaultPoint::AfterDescriptorRecord(1), 1),
        (BuildFaultPoint::AfterDescriptorSlot(1), 1),
        (BuildFaultPoint::AfterDescriptorRecord(2), 2),
        (BuildFaultPoint::AfterDescriptorSlot(2), 2),
        (BuildFaultPoint::BeforePublication, 2),
    ] {
        let retirements = fragments.fragment_domain.lifecycle_snapshot().retirements;
        let (store, backing_probe) = fragment_persistent_store(&domain, &fragments);
        reset_test_lifecycle();
        let rejection =
            RegionSetOwner::build_with_fault(&domain.lease, hamt_only_input(&store, 2, 2), fault)
                .err()
                .expect("every selected detached build boundary is prepublication");
        assert!(matches!(
            rejection,
            B5BuildRejection::Injected(observed) if observed == fault
        ));
        assert_eq!(Arc::strong_count(&store), 1);
        assert!(backing_probe.upgrade().is_some());
        let snapshot = test_lifecycle();
        assert_eq!(snapshot.allocation_attempts, 1);
        assert_eq!(snapshot.allocations, 1);
        assert_eq!(snapshot.deallocations, 1);
        assert_eq!(snapshot.initialized_records_dropped, expected_drops);
        assert_eq!(snapshot.close_terminalizations, 0);
        assert_eq!(snapshot.drop_terminalizations, 0);
        assert_eq!(snapshot.exhaustion_terminalizations, 0);
        drop(store);
        assert!(backing_probe.upgrade().is_none());
        assert_eq!(
            fragments.fragment_domain.lifecycle_snapshot().retirements,
            retirements + 1
        );
    }

    for (fault, expected_candidate_drops) in [
        (RelocationFaultPoint::BeforeDescriptorAllocation(1), 0),
        (RelocationFaultPoint::AfterDescriptorPayloadClone(1), 0),
        (RelocationFaultPoint::AfterDescriptorRecord(1), 1),
        (RelocationFaultPoint::AfterDescriptorSlot(1), 1),
        (RelocationFaultPoint::BeforeDescriptorAllocation(2), 1),
        (RelocationFaultPoint::AfterDescriptorPayloadClone(2), 1),
        (RelocationFaultPoint::AfterDescriptorRecord(2), 2),
        (RelocationFaultPoint::AfterDescriptorSlot(2), 2),
        (RelocationFaultPoint::BeforeSwap, 2),
    ] {
        let retirements = fragments.fragment_domain.lifecycle_snapshot().retirements;
        let (store, backing_probe) = fragment_persistent_store(&domain, &fragments);
        let owner = RegionSetOwner::build(&domain.lease, hamt_only_input(&store, 2, 2)).unwrap();
        let roots = vec![external_word(1), external_word(2), external_word(1)].into_boxed_slice();
        let original_roots = roots.clone();
        let original_roots_address = roots.as_ptr().addr();
        let source = owner_projection_state(&owner);
        assert_eq!(Arc::strong_count(&store), 7);
        reset_test_lifecycle();

        let B5RelocationFailure {
            owner,
            roots,
            rejection,
        } = owner
            .grow_stopped_with_fault(
                roots,
                B5Growth {
                    young_capacity: 0,
                    old_capacity: 0,
                    cold_capacity: 4,
                },
                fault,
            )
            .err()
            .expect("every selected detached relocation boundary is pre-swap");
        assert!(matches!(
            rejection,
            B5RelocationRejection::Injected(observed) if observed == fault
        ));
        assert_eq!(roots, original_roots);
        assert_eq!(roots.as_ptr().addr(), original_roots_address);
        assert_eq!(owner_projection_state(&owner), source);
        assert_eq!(Arc::strong_count(&store), 7);
        let snapshot = test_lifecycle();
        assert_eq!(snapshot.allocations, 1);
        assert_eq!(snapshot.deallocations, 1);
        assert_eq!(
            snapshot.initialized_records_dropped,
            expected_candidate_drops
        );
        assert_eq!(snapshot.relocation_attempts, 1);
        assert_eq!(snapshot.relocation_commits, 0);

        owner.close();
        assert_eq!(Arc::strong_count(&store), 1);
        let snapshot = test_lifecycle();
        assert_eq!(snapshot.deallocations, 2);
        assert_eq!(
            snapshot.initialized_records_dropped,
            expected_candidate_drops + 2
        );
        assert_eq!(snapshot.close_terminalizations, 1);
        drop(store);
        assert!(backing_probe.upgrade().is_none());
        assert_eq!(
            fragments.fragment_domain.lifecycle_snapshot().retirements,
            retirements + 1
        );
    }

    let retirements = fragments.fragment_domain.lifecycle_snapshot().retirements;
    let (store, backing_probe) = fragment_persistent_store(&domain, &fragments);
    let owner = RegionSetOwner::build(&domain.lease, hamt_only_input(&store, 2, 2)).unwrap();
    let first = owner
        .descriptor_reference(NonZeroU32::new(1).unwrap())
        .unwrap();
    let second = owner
        .descriptor_reference(NonZeroU32::new(2).unwrap())
        .unwrap();
    let roots = vec![external_word(1), external_word(2), external_word(1)].into_boxed_slice();
    let source_roots_address = roots.as_ptr().addr();
    assert_eq!(Arc::strong_count(&store), 7);
    reset_test_lifecycle();
    let success = owner
        .grow_stopped(
            roots,
            B5Growth {
                young_capacity: 0,
                old_capacity: 0,
                cold_capacity: 4,
            },
        )
        .ok()
        .expect("the detached alias graph commits with one owner swap");
    assert_ne!(success.roots.as_ptr().addr(), source_roots_address);
    assert_eq!(
        success.roots.as_ref(),
        [external_word(1), external_word(2), external_word(1)]
    );
    for stale_reference in [first, second] {
        assert!(matches!(
            success.owner.project_hamt_descriptor(stale_reference),
            Err(B5ProjectionRejection::ScopeEpochMismatch { .. })
        ));
        let reference = success
            .owner
            .descriptor_reference(stale_reference.one_based_slot)
            .unwrap();
        assert!(Arc::ptr_eq(
            &success
                .owner
                .project_hamt_descriptor(reference)
                .unwrap()
                .store,
            &store
        ));
    }
    assert_eq!(
        success.owner.scan_binary_vheap(&success.roots).unwrap(),
        B5BinaryVHeapScan::default()
    );
    assert_eq!(Arc::strong_count(&store), 7);
    let snapshot = test_lifecycle();
    assert_eq!(snapshot.allocations, 1);
    assert_eq!(snapshot.deallocations, 1);
    assert_eq!(snapshot.initialized_records_dropped, 2);
    assert_eq!(snapshot.relocation_attempts, 1);
    assert_eq!(snapshot.relocation_commits, 1);
    drop(store);
    assert!(backing_probe.upgrade().is_some());
    success.owner.close();
    assert!(backing_probe.upgrade().is_none());
    let snapshot = test_lifecycle();
    assert_eq!(snapshot.deallocations, 2);
    assert_eq!(snapshot.initialized_records_dropped, 4);
    assert_eq!(snapshot.close_terminalizations, 1);
    assert_eq!(
        fragments.fragment_domain.lifecycle_snapshot().retirements,
        retirements + 1
    );
}

#[test]
fn b5_empty_owner_is_header_only_and_terminalizes_once() {
    let domain = Domain::new();

    assert_eq!(
        size_of::<RegionSetOwner>(),
        size_of::<Option<ControlBox<RegionSetCore, OriginAllocator>>>()
    );
    assert_eq!(
        align_of::<RegionSetOwner>(),
        align_of::<Option<ControlBox<RegionSetCore, OriginAllocator>>>()
    );
    reset_test_lifecycle();
    let owner = RegionSetOwner::build(&domain.lease, FreshB5Input::empty()).unwrap();
    assert!(owner.is_empty().unwrap());
    assert_eq!(owner.requested_bytes().unwrap(), size_of::<RegionSetCore>());
    owner.close();
    assert_eq!(
        test_lifecycle(),
        TestLifecycleSnapshot {
            allocation_attempts: 1,
            allocations: 1,
            deallocations: 1,
            close_terminalizations: 1,
            ..TestLifecycleSnapshot::default()
        }
    );

    reset_test_lifecycle();
    drop(RegionSetOwner::build(&domain.lease, FreshB5Input::empty()).unwrap());
    assert_eq!(test_lifecycle().drop_terminalizations, 1);
    assert_eq!(test_lifecycle().deallocations, 1);

    reset_test_lifecycle();
    let exhausted = DescriptorSlotGeneration::for_test(NonZeroU64::MAX);
    assert_eq!(
        exhausted.successor(),
        Err(DescriptorSlotGenerationExhausted)
    );
    RegionSetOwner::build(&domain.lease, FreshB5Input::empty())
        .unwrap()
        .terminalize_exhausted();
    assert_eq!(test_lifecycle().exhaustion_terminalizations, 1);
    assert_eq!(test_lifecycle().deallocations, 1);
}

#[test]
fn collection_lease_receipts_keep_store_identity_and_retry_refusal() {
    let domain = Domain::new();
    let make_store = || {
        PersistentMapStore::from_hamt_pairs_last_wins(
            domain.vm.clone(),
            vec![(persistent_small(1), persistent_small(2))],
        )
        .unwrap()
    };
    let first = make_store();
    let second = make_store();
    let fault = PersistentMapFault::BeforeExternalLeaseObservation;
    let mut totals = B5CollectionLeaseTotals::default();
    let expected = totals.observe(&first).unwrap();
    arm_persistent_map_fault(fault);
    assert_eq!(totals.observe(&first).unwrap(), expected);
    assert!(matches!(
        totals.observe(&second),
        Err(B5RelocationRejection::PersistentMap(PersistentMapRejection::FaultInjected(observed)))
            if observed == fault
    ));
    // A refused census must run again, rather than becoming a receipt.
    arm_persistent_map_fault(fault);
    assert!(totals.observe(&second).is_err());
    assert_eq!(totals.observe(&second).unwrap(), expected);

    let scratch_attempts = first
        .external_lease_census()
        .unwrap()
        .scratch
        .reserve_attempts;
    for ordinal in 0..scratch_attempts {
        let mut totals = B5CollectionLeaseTotals::default();
        let fault = PersistentMapFault::BeforeTransitiveCensusReserve { ordinal };
        arm_persistent_map_fault(fault);
        assert!(totals.observe(&first).is_err());
        // Retrying this same cache must enter the physical census again.
        arm_persistent_map_fault(fault);
        assert!(totals.observe(&first).is_err());
        assert_eq!(totals.observe(&first).unwrap(), expected);
    }
}

#[test]
fn collection_lease_receipts_reuse_source_totals_with_exact_generation_charges() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let binary = fragments.leased_binary_root(
        BinaryStorage::ordinary(Arc::from(vec![0xa5; 65])),
        ObjectKind::Binary,
        520,
        0,
    );
    let store = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domain.vm.clone(),
            vec![(persistent_small(1), binary)],
        )
        .unwrap(),
    );
    for mode in [B5CollectionMode::Minor, B5CollectionMode::Full] {
        let input = FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            hamt_descriptors: vec![
                hamt_descriptor_for_store_generation(&store, 0, BinaryLeaseGeneration::Young),
                hamt_descriptor_for_store_generation(&store, 1, BinaryLeaseGeneration::Old),
            ]
            .into_boxed_slice(),
            descriptor_capacity: 3,
        };
        let owner = RegionSetOwner::build(&domain.lease, input).unwrap();
        let roots = [external_word(1), external_word(2), external_word(1)];
        let mut trace = match owner
            .prepare_stopped_collection_with_admission(
                Some(&domain.lease),
                &roots,
                mode,
                Some(RegionSetCollectionRootRange { start: 1, len: 1 }),
                &RelocationFaultSelector::default(),
                |_| false,
                |_| unreachable!("refused admission does not select geometry"),
            )
            .unwrap()
        {
            PreparedB5CollectionAttempt::Deferred(trace) => trace,
            _ => panic!("admission must retain the source trace"),
        };
        assert_eq!(trace.reachability.binary_vheap.young_leases, 1);
        assert_eq!(trace.reachability.binary_vheap.old_leases, 1);
        assert_eq!(
            trace.reachability.binary_vheap.young_words,
            65 / BEAM_WORD_BYTES
        );
        assert_eq!(
            trace.reachability.binary_vheap.old_words,
            65 / BEAM_WORD_BYTES
        );
        let expected = trace
            .reachability
            .binary_vheap
            .after_collection(mode, trace.reachability.young_binary_survivors)
            .unwrap();
        let before_roots = roots;
        let source = LiveB5Source::open(&owner).unwrap();
        arm_persistent_map_fault(PersistentMapFault::BeforeExternalLeaseObservation);
        let prepared = owner
            .finish_stopped_collection_trace(
                Some(&domain.lease),
                &roots,
                source,
                &mut trace,
                0,
                None,
                &RelocationFaultSelector::default(),
            )
            .unwrap();
        assert_eq!(prepared.report.binary_vheap, expected);
        assert_eq!(roots, before_roots);
        // The armed fault survived candidate validation, proving that it used
        // the successful source receipt. Consume it before the next case.
        assert!(store.external_lease_census().is_err());
        for slot in 1..=2 {
            let reference = prepared
                .candidate
                .descriptor_reference(NonZeroU32::new(slot).unwrap())
                .unwrap();
            assert!(Arc::ptr_eq(
                &prepared
                    .candidate
                    .project_hamt_descriptor(reference)
                    .unwrap()
                    .store,
                &store,
            ));
        }
    }
}

#[test]
#[ignore = "matched collection preparation workload for external fixed-counter runs"]
fn measure_collection_lease_census() {
    let parameter = |name: &str, default: usize| {
        std::env::var(name)
            .ok()
            .map(|value| value.parse::<usize>().unwrap())
            .unwrap_or(default)
    };
    let entries = parameter("DREAMVM_COLLECTION_ENTRIES", 1024);
    let descriptors = parameter("DREAMVM_COLLECTION_DESCRIPTORS", 1);
    #[cfg(not(feature = "collection-lease-observation"))]
    let repetitions = parameter("DREAMVM_COLLECTION_REPS", 100);
    let binary = parameter("DREAMVM_COLLECTION_BINARY", 0) != 0;
    let nested = parameter("DREAMVM_COLLECTION_NESTED", 0) != 0;
    let versions = parameter("DREAMVM_COLLECTION_VERSIONS", 1);
    assert!((1..=2).contains(&versions));
    let mode = if parameter("DREAMVM_COLLECTION_MINOR", 0) == 0 {
        B5CollectionMode::Full
    } else {
        B5CollectionMode::Minor
    };
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let binary_bytes: Option<Arc<[u8]>> = binary.then(|| Arc::from(vec![0xa5; 65]));
    let make_value = || match &binary_bytes {
        Some(bytes) => fragments.leased_binary_root(
            BinaryStorage::ordinary(Arc::clone(bytes)),
            ObjectKind::Binary,
            520,
            0,
        ),
        None => persistent_small(7),
    };
    let make_store = || {
        PersistentMapStore::from_hamt_pairs_last_wins(
            domain.vm.clone(),
            (0..entries)
                .map(|index| {
                    (
                        persistent_small(i64::try_from(index).unwrap()),
                        make_value(),
                    )
                })
                .collect(),
        )
        .unwrap()
    };
    let store = if nested {
        let inner = PersistentRoot::from_nested_store_edge(PersistentNestedStoreEdge::from_shared(
            Arc::new(make_store()),
        ));
        // Keep outer construction bounded while the transitive physical
        // census still visits the complete large inner Store once.
        Arc::new(
            PersistentMapStore::from_hamt_pairs_last_wins(
                domain.vm.clone(),
                vec![
                    (persistent_small(0), inner.clone()),
                    (persistent_small(1), inner),
                ],
            )
            .unwrap(),
        )
    } else {
        Arc::new(make_store())
    };
    let version = if versions == 2 {
        Some(Arc::new(
            store
                .put_independent(
                    persistent_small(i64::try_from(entries).unwrap()),
                    make_value(),
                )
                .unwrap()
                .0,
        ))
    } else {
        None
    };
    let mut input = hamt_only_input(&store, descriptors, descriptors);
    if let Some(version) = &version {
        for (index, descriptor) in input.hamt_descriptors.iter_mut().enumerate() {
            if index % 2 != 0 {
                *descriptor = hamt_descriptor_for_store(version, index);
            }
        }
    }
    if descriptors == 0 {
        input.young = direct_input(2, DirectStartShape::Boxed);
    }
    let owner = RegionSetOwner::build(&domain.lease, input).unwrap();
    let mut roots: Vec<_> = (1..=descriptors)
        .map(|slot| external_word(u32::try_from(slot).unwrap()))
        .collect();
    if descriptors == 0 {
        roots.push(
            LiveB5Source::open(&owner)
                .unwrap()
                .direct_root_word(DirectSpace::Young, 0)
                .unwrap(),
        );
    }
    #[cfg(feature = "collection-lease-observation")]
    {
        // Allocation evidence uses a separate executable composition and never
        // changes the already-frozen ordinary timing products.
        collection_lease_resources::measure(&owner, &roots, mode);
        eprintln!(
            "collection_lease_resources entries={entries} descriptors={descriptors} binary={binary} nested={nested} versions={versions} mode={mode:?}"
        );
    }
    #[cfg(not(feature = "collection-lease-observation"))]
    {
        let started = std::time::Instant::now();
        let mut digest = 0usize;
        for _ in 0..repetitions {
            let prepared = owner
                .prepare_stopped_collection(
                    Some(&domain.lease),
                    &roots,
                    mode,
                    None,
                    &RelocationFaultSelector::default(),
                )
                .unwrap();
            digest =
                digest.wrapping_add(std::hint::black_box(prepared.report.reachable_descriptors));
            std::hint::black_box(prepared);
        }
        eprintln!(
            "collection_lease_census entries={entries} descriptors={descriptors} binary={binary} nested={nested} versions={versions} mode={mode:?} repetitions={repetitions} elapsed_ns={} digest={digest}",
            started.elapsed().as_nanos()
        );
    }
}

#[cfg(feature = "collection-lease-observation")]
pub(super) mod collection_lease_resources {
    use super::*;
    use crate::collection_allocation_observation::{
        CollectionAllocationPhase, CollectionAllocationSnapshot, CollectionScope,
        observe_collection_allocations,
    };
    use dreamvm_alloc::{AllocationCategory, AllocationSnapshot, VmAccounting};
    use std::cell::RefCell;

    #[global_allocator]
    static ALLOCATOR: dreamvm_alloc::Allocator<std::alloc::System> =
        dreamvm_alloc::Allocator::system();

    pub(in super::super) fn observe_global() -> dreamvm_alloc::GlobalObservation {
        ALLOCATOR.observe_global().unwrap()
    }

    type PhaseObservation = (
        VmAccounting,
        Option<(CollectionAllocationSnapshot, AllocationSnapshot)>,
    );

    // Fixed phase storage, following the existing collection observer. The
    // callback only reads the original accounting authority and stores scalars.
    thread_local! {
        static PHASE: RefCell<Option<PhaseObservation>> =
            const { RefCell::new(None) };
    }

    fn record(phase: CollectionAllocationSnapshot) {
        if phase.phase != CollectionAllocationPhase::Prepared {
            return;
        }
        PHASE.with(|state| {
            let mut state = state.borrow_mut();
            let (accounting, prepared) = state.as_mut().expect("isolated resource scope");
            *prepared = Some((phase, accounting.snapshot().unwrap()));
        });
    }

    pub(super) fn measure(owner: &RegionSetOwner, roots: &[ExecutionWord], mode: B5CollectionMode) {
        let prepare = || {
            owner
                .prepare_stopped_collection(
                    None,
                    roots,
                    mode,
                    None,
                    &RelocationFaultSelector::default(),
                )
                .unwrap()
        };

        // Before global observation, OriginAllocator uses Global too. This
        // separate pass therefore counts every preparation allocation and
        // reallocation through the existing thread-local allocation counter.
        // After observation direct OriginAllocator traffic bypasses that
        // counter, so do not mislabel the resource pass count as complete.
        let allocations_before = dreamvm_alloc::thread_allocations();
        let prepared = prepare();
        let allocations = dreamvm_alloc::thread_allocations() - allocations_before;
        drop(prepared);

        let observation = ALLOCATOR.observe_global().unwrap();
        let accounting = VmAccounting::try_new().unwrap();
        // This isolated synchronous preparation is the entire measured VM
        // allocation scope. Source/shared backing is constructed beforehand.
        accounting.certify_complete_contexts(observation);
        let context = accounting.context(AllocationCategory::Processes);
        PHASE.with(|state| *state.borrow_mut() = Some((accounting.clone(), None)));
        let observer = observe_collection_allocations(record).unwrap();
        let kind = match mode {
            B5CollectionMode::Minor => RegionSetCollectionKind::Minor,
            _ => RegionSetCollectionKind::Full,
        };
        let before = accounting.snapshot().unwrap();
        let (
            prepared,
            receipt_entries,
            receipt_initial_capacity,
            receipt_final_capacity,
            receipt_allocation_calls,
        ) = {
            let _collection = CollectionScope::enter(kind);
            context.with_scope(|| {
                // Split the existing preparation at its ordinary deferred
                // boundary to inspect only the private receipt scalars. The
                // same source and candidate authorities still do all work.
                let mut trace = match owner
                    .prepare_stopped_collection_with_admission(
                        None,
                        roots,
                        mode,
                        None,
                        &RelocationFaultSelector::default(),
                        |_| false,
                        |_| unreachable!("refused admission does not select geometry"),
                    )
                    .unwrap()
                {
                    PreparedB5CollectionAttempt::Deferred(trace) => trace,
                    _ => panic!("the observer retains the original preparation trace"),
                };
                let prepared = owner
                    .finish_stopped_collection_trace(
                        None,
                        roots,
                        LiveB5Source::open(owner).unwrap(),
                        &mut trace,
                        0,
                        None,
                        &RelocationFaultSelector::default(),
                    )
                    .unwrap();
                let receipt = (
                    trace.lease_totals.successful.len(),
                    trace.lease_totals.initial_capacity,
                    trace.lease_totals.successful.capacity(),
                    trace.lease_totals.reserve_allocation_calls,
                );
                drop(trace);
                (prepared, receipt.0, receipt.1, receipt.2, receipt.3)
            })
        };
        let returned = accounting.snapshot().unwrap();
        let (phase, during) = PHASE.with(|state| state.borrow_mut().take().unwrap().1.unwrap());
        drop(observer);
        assert_eq!(
            returned.system, 0,
            "receipt scratch expires before preparation returns"
        );
        drop(prepared);
        let dropped = accounting.snapshot().unwrap();
        assert_eq!(before.total, 0);
        assert_eq!(
            dropped.total, 0,
            "all preparation-born output and scratch retire"
        );
        // All non-receipt requests use Processes. The actual candidate backing
        // request is reported by the existing source/candidate observer.
        let prepared_non_candidate = during.processes.checked_sub(phase.candidate_bytes).unwrap();
        let prepared_scratch = during.total.checked_sub(returned.total).unwrap();
        // These bounded resource cases admit at most two top-level Stores.
        // One observed allocation and unchanged capacity rule out a resize;
        // only then is the retained receipt request also its requested peak.
        assert!(
            receipt_entries <= 2,
            "resource evidence is bounded to one/two Store cases"
        );
        assert_eq!(receipt_allocation_calls, u64::from(receipt_entries != 0));
        assert_eq!(receipt_initial_capacity, receipt_final_capacity);
        let receipt_peak = during.system;

        eprintln!(
            "collection_lease_resources allocation_and_reallocation_calls={allocations} prepared_current_requested_bytes={} prepared_candidate_backing_requested_bytes={} prepared_non_candidate_requested_bytes={prepared_non_candidate} prepared_scratch_requested_bytes={prepared_scratch} prepared_receipt_table_requested_bytes={} receipt_entries={receipt_entries} receipt_initial_capacity={receipt_initial_capacity} receipt_final_capacity={receipt_final_capacity} receipt_reserve_allocation_calls={receipt_allocation_calls} bounded_receipt_peak_requested_bytes={receipt_peak} returned_current_requested_bytes={} after_drop_current_requested_bytes={} observed_phase_max_requested_bytes={} true_peak_requested_bytes=unavailable allocator_metadata_bytes=unavailable rss_bytes=unavailable",
            during.total,
            phase.candidate_bytes,
            during.system,
            returned.total,
            dropped.total,
            during.total.max(returned.total)
        );
    }
}

#[test]
fn b5_literal_source_cohort_preserves_original_projection_and_compacts_together() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let (key, key_probe) = fragments.tuple_root(&[7]);
    let (value, value_probe) = fragments.tuple_root(&[9, 11]);
    let forest = Arc::new(
        PersistentSemanticForest::from_persistent_binding_roots(key.clone(), value.clone())
            .unwrap(),
    );
    let binding = PersistentRoot::from_persistent_term_value(
        value.fragment_root().unwrap().clone(),
        std::num::NonZeroUsize::new(8),
        Some(Arc::clone(&forest)),
    );
    let source = Arc::clone(binding.persistent_term_source().unwrap());
    let count = NonZeroU32::new(u32::try_from(forest.literal_sources.len()).unwrap()).unwrap();
    assert_eq!(count.get(), 2);
    let mut descriptors = vec![Some(float(3.5))];
    for selection in &forest.literal_sources {
        descriptors.push(Some(ResidentDescriptorInput::LiteralArea(
            ResidentLiteralAreaDescriptor {
                source: Arc::clone(&source),
                selection: *selection,
                first_slot: NonZeroU32::new(2).unwrap(),
                slot_count: count,
            },
        )));
    }
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: descriptors.into_boxed_slice(),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 3,
        },
    )
    .unwrap();
    drop(binding);
    drop(key);
    drop(value);
    drop(forest);
    let opened = LiveB5Source::open(&owner).unwrap();
    let literal = opened.core.cold[2].record.literal_area();
    let root = opened
        .literal_projection_word(
            literal,
            source
                .literal_forest
                .as_ref()
                .unwrap()
                .literal_root_projection(1)
                .unwrap(),
        )
        .unwrap();
    assert_eq!(root, external_word(3));
    let value = RegionSetTermRef {
        owner: &owner,
        word: root,
        source: Some(&opened),
        _thread_bound: PhantomData,
    };
    assert_eq!(value.tuple_arity().unwrap(), Some(2));
    assert_eq!(
        value
            .with_tuple_element(0, |child| child.as_small())
            .unwrap(),
        Some(Some(9))
    );
    assert_eq!(
        value
            .with_tuple_element(1, |child| child.as_small())
            .unwrap(),
        Some(Some(11))
    );
    assert_eq!(value.shared_copy_words().unwrap(), 0);
    let before_detach = owner_projection_state(&owner);
    for copy_literals in [false, true] {
        let roots = [root, root];
        let traversal = trace_region_set_detach_cohort(
            &opened,
            &roots,
            RegionSetFragmentDetachFaultSelector::default(),
            copy_literals,
        )
        .unwrap();
        let detached = seal_region_set_detach_traversal(
            &owner,
            &domain.lease,
            &roots,
            traversal,
            RegionSetFragmentDetachFaultSelector::default(),
        )
        .unwrap();
        assert_eq!(
            detached.report.copied_objects,
            if copy_literals { 2 } else { 1 }
        );
        assert_eq!(
            detached.report.segment_live_words,
            if copy_literals { 6 } else { 3 }
        );
        assert_eq!(detached.report.manifest_leases, 0);
        let terms = detached
            .fragment
            .into_owned_roots()
            .unwrap()
            .into_terms()
            .collect::<Vec<_>>();
        let first = terms[0].clone_persistent_root_for_semantics();
        let second = terms[1].clone_persistent_root_for_semantics();
        assert!(first.persistent_term_source().is_none());
        assert!(second.persistent_term_source().is_none());
        assert_eq!(
            first.resolve_fragment().unwrap().unwrap()
                == second.resolve_fragment().unwrap().unwrap(),
            !copy_literals
        );
        assert_eq!(owner_projection_state(&owner), before_detach);
    }
    assert_eq!(
        owner.requested_bytes().unwrap(),
        physical_requested_bytes(&owner)
    );
    let collected = owner.collect_stopped(Box::new([root])).ok().unwrap();
    assert_eq!(collected.report.reachable_descriptors, 2);
    assert_eq!(collected.roots.as_ref(), &[external_word(2)]);
    let opened = LiveB5Source::open(&collected.owner).unwrap();
    for index in 0..2 {
        let literal = opened.core.cold[index].record.literal_area();
        assert_eq!(literal.first_slot.get(), 1);
        assert_eq!(literal.slot_count.get(), 2);
        assert!(Arc::ptr_eq(&literal.source, &source));
    }
    assert_eq!(
        collected.owner.requested_bytes().unwrap(),
        physical_requested_bytes(&collected.owner)
    );
    collected.owner.close();
    assert!(key_probe.upgrade().is_some());
    assert!(value_probe.upgrade().is_some());
    drop(source);
    assert!(key_probe.upgrade().is_none());
    assert!(value_probe.upgrade().is_none());
}

#[test]
fn b5_detach_coordinates_keep_source_offsets_and_shapes_distinct() {
    let coordinate = |offset, kind| {
        let word = ExecutionWord::external(kind, 3, offset).unwrap();
        let DecodedExecutionWord::External(reference) = word.decode().unwrap() else {
            panic!("external constructor yields an external word");
        };
        RegionSetDetachCoordinate::descriptor(2, DescriptorSlotGeneration::INITIAL, reference)
    };
    let first = coordinate(4, ExternalKind::Boxed);
    let second = coordinate(8, ExternalKind::Boxed);
    let cons = coordinate(4, ExternalKind::Cons);
    let mut ordinals = std::collections::HashMap::new();
    assert_eq!(ordinals.insert(first, 0), None);
    assert_eq!(ordinals.insert(second, 1), None);
    assert_eq!(ordinals.insert(cons, 2), None);
    assert_eq!(ordinals.get(&coordinate(4, ExternalKind::Boxed)), Some(&0));
    assert_eq!(ordinals.get(&coordinate(8, ExternalKind::Boxed)), Some(&1));
    assert_eq!(ordinals.get(&coordinate(4, ExternalKind::Cons)), Some(&2));
}

#[test]
fn b5_literal_source_admission_refuses_foreign_and_incomplete_cohorts() {
    fn source(fragments: &HamtFragmentDomain) -> Arc<PersistentTermValueSource> {
        let (key, _) = fragments.tuple_root(&[7]);
        let (value, _) = fragments.tuple_root(&[9, 11]);
        let forest = Arc::new(
            PersistentSemanticForest::from_persistent_binding_roots(key.clone(), value.clone())
                .unwrap(),
        );
        let binding = PersistentRoot::from_persistent_term_value(
            value.fragment_root().unwrap().clone(),
            std::num::NonZeroUsize::new(8),
            Some(forest),
        );
        Arc::clone(binding.persistent_term_source().unwrap())
    }
    fn input(source: &Arc<PersistentTermValueSource>) -> FreshB5Input {
        let forest = source.literal_forest.as_ref().unwrap();
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: forest
                .literal_sources
                .iter()
                .map(|selection| {
                    Some(ResidentDescriptorInput::LiteralArea(
                        ResidentLiteralAreaDescriptor {
                            source: Arc::clone(source),
                            selection: *selection,
                            first_slot: NonZeroU32::new(1).unwrap(),
                            slot_count: NonZeroU32::new(
                                u32::try_from(forest.literal_sources.len()).unwrap(),
                            )
                            .unwrap(),
                        },
                    ))
                })
                .collect::<Vec<_>>()
                .into_boxed_slice(),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: forest.literal_sources.len(),
        }
    }
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let original = source(&fragments);
    let other = source(&fragments);
    let foreign_domain = Domain::new();
    let foreign_fragments = HamtFragmentDomain::new(&foreign_domain.vm);
    let foreign = source(&foreign_fragments);
    let before = test_lifecycle().allocations;
    assert!(matches!(
        RegionSetOwner::build(&domain.lease, input(&foreign)),
        Err(B5BuildRejection::ForeignLiteralAreaSource { one_based_slot: 1 })
    ));
    assert_eq!(test_lifecycle().allocations, before);
    for case in 0..5 {
        let mut candidate = input(&original);
        match case {
            0 => candidate.resident_descriptors[1] = Some(float(1.0)),
            1 => {
                let Some(ResidentDescriptorInput::LiteralArea(last)) =
                    &mut candidate.resident_descriptors[1]
                else {
                    unreachable!()
                };
                last.source = Arc::clone(&other);
            }
            2 => candidate.resident_descriptors.swap(0, 1),
            3 => {
                let Some(ResidentDescriptorInput::LiteralArea(first)) =
                    &mut candidate.resident_descriptors[0]
                else {
                    unreachable!()
                };
                first.first_slot = NonZeroU32::new(2).unwrap();
            }
            4 => {
                let Some(ResidentDescriptorInput::LiteralArea(first)) =
                    &mut candidate.resident_descriptors[0]
                else {
                    unreachable!()
                };
                first.slot_count = NonZeroU32::new(1).unwrap();
            }
            _ => unreachable!(),
        }
        let before = test_lifecycle().allocations;
        assert!(
            matches!(
                RegionSetOwner::build(&domain.lease, candidate),
                Err(B5BuildRejection::InvalidLiteralAreaCohort { one_based_slot: 1 })
            ),
            "case {case}"
        );
        assert_eq!(test_lifecycle().allocations, before);
    }
    let mut owner = RegionSetOwner::build(&domain.lease, input(&original)).unwrap();
    let DecodedExecutionWord::External(reference) = external_word(2).decode().unwrap() else {
        unreachable!()
    };
    // Deliberate test-only corruption exercises the common read guard even
    // when the normal admitting constructor is bypassed.
    for slot in &mut owner.core.as_mut().unwrap().cold {
        let physical::ColdRecord::LiteralArea(record) = &mut slot.record else {
            unreachable!()
        };
        record.source = Arc::clone(&foreign);
    }
    {
        let opened = LiveB5Source::open(&owner).unwrap();
        assert!(matches!(
            opened.validate_external(reference, RelocationWordLocation::Root(0)),
            Err(B5RelocationRejection::PersistentMap(
                PersistentMapRejection::ForeignRoot
            ))
        ));
        assert!(opened.literal_fragment_source(reference).is_err());
        assert!(opened.literal_field_word(reference, 0).is_err());
    }
    for (index, slot) in owner.core.as_mut().unwrap().cold.iter_mut().enumerate() {
        let physical::ColdRecord::LiteralArea(record) = &mut slot.record else {
            unreachable!()
        };
        record.source = Arc::clone(if index == 0 { &original } else { &other });
    }
    {
        let opened = LiveB5Source::open(&owner).unwrap();
        assert!(matches!(
            opened.validate_external(reference, RelocationWordLocation::Root(0)),
            Err(B5RelocationRejection::ExternalShapeMismatch { .. })
        ));
        assert!(opened.literal_field_word(reference, 0).is_err());
    }
    let physical::ColdRecord::LiteralArea(record) =
        &mut owner.core.as_mut().unwrap().cold[1].record
    else {
        unreachable!()
    };
    record.source = Arc::clone(&original);
    original.retire();
    assert!(!original.publication.can_borrow());
    let opened = LiveB5Source::open(&owner).unwrap();
    opened
        .validate_external(reference, RelocationWordLocation::Root(0))
        .unwrap();
    assert_eq!(
        opened.literal_field_word(reference, 0).unwrap(),
        ExecutionWord::small(9).unwrap()
    );
    owner.close();
}

#[test]
fn b5_literal_binary_detach_keeps_original_carriers_and_copy_purpose() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    for (fragment, objects, words, leases) in [
        (
            fragments.sealed_inline_binary(ObjectKind::BitBinary, 9, &[0]),
            1,
            4,
            0,
        ),
        (
            fragments.sealed_leased_binary(
                BinaryStorage::ordinary(Arc::from(vec![0x5a; 65])),
                ObjectKind::BitBinary,
                513,
                7,
                1,
            ),
            1,
            5,
            1,
        ),
        // These shells share a payload owner, but have distinct original
        // carrier loci. They must not collapse to one manifest owner entry.
        (
            fragments
                .sealed_many_leased_binaries(BinaryStorage::ordinary(Arc::from(vec![0x6b; 65])), 2),
            3,
            13,
            2,
        ),
    ] {
        let shared = fragment.into_shared().unwrap();
        let group = shared.publish_roots().unwrap();
        drop(shared);
        let value = PersistentRoot::from_fragment_group(group, 0).unwrap();
        let forest = Arc::new(
            PersistentSemanticForest::from_persistent_binding_roots(
                PersistentRoot::inline(PortableImmediate::small(7).unwrap()),
                value.clone(),
            )
            .unwrap(),
        );
        let area_words =
            crate::execution_word::persistent_map_store::persistent_literal_area_words(&forest)
                .unwrap()
                .expect("the original binary families have a complete area census");
        let binding = PersistentRoot::from_persistent_term_value(
            value.fragment_root().unwrap().clone(),
            std::num::NonZeroUsize::new(usize::try_from(area_words).unwrap()),
            Some(Arc::clone(&forest)),
        );
        let source = Arc::clone(binding.persistent_term_source().unwrap());
        let count = NonZeroU32::new(u32::try_from(forest.literal_sources.len()).unwrap()).unwrap();
        let descriptors = forest
            .literal_sources
            .iter()
            .map(|selection| {
                Some(ResidentDescriptorInput::LiteralArea(
                    ResidentLiteralAreaDescriptor {
                        source: Arc::clone(&source),
                        selection: *selection,
                        first_slot: NonZeroU32::new(1).unwrap(),
                        slot_count: count,
                    },
                ))
            })
            .collect::<Vec<_>>()
            .into_boxed_slice();
        let owner = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young: FreshDirectInput::empty(),
                old: FreshDirectInput::empty(),
                resident_descriptors: descriptors,
                hamt_descriptors: Box::new([]),
                descriptor_capacity: count.get() as usize,
            },
        )
        .unwrap();
        let opened = LiveB5Source::open(&owner).unwrap();
        let root = opened
            .literal_projection_word(
                opened.core.cold[0].record.literal_area(),
                forest.literal_root_projection(1).unwrap(),
            )
            .unwrap();
        // Retirement ends new borrowing, but cannot invalidate a retained
        // original source while an existing holder copies its shells.
        source.retire();
        let before = owner_projection_state(&owner);
        for copy_literals in [false, true] {
            let roots = [root, root];
            let mut traversal = trace_region_set_detach_cohort(
                &opened,
                &roots,
                RegionSetFragmentDetachFaultSelector::default(),
                copy_literals,
            )
            .unwrap();
            refresh_detach_traversal_after_collection(&owner, &mut traversal).unwrap();
            let detached = seal_region_set_detach_traversal(
                &owner,
                &domain.lease,
                &roots,
                traversal,
                RegionSetFragmentDetachFaultSelector::default(),
            )
            .unwrap();
            let occurrences = if copy_literals { 2 } else { 1 };
            assert_eq!(detached.report.copied_objects, objects * occurrences);
            assert_eq!(detached.report.segment_live_words, words * occurrences);
            assert_eq!(detached.report.manifest_leases, leases * occurrences);
            let terms = detached
                .fragment
                .into_owned_roots()
                .unwrap()
                .into_terms()
                .collect::<Vec<_>>();
            let first = terms[0].clone_persistent_root_for_semantics();
            let second = terms[1].clone_persistent_root_for_semantics();
            assert!(first.persistent_term_source().is_none());
            assert!(second.persistent_term_source().is_none());
            assert_eq!(
                first.resolve_fragment().unwrap().unwrap()
                    == second.resolve_fragment().unwrap().unwrap(),
                !copy_literals
            );
            assert_eq!(owner_projection_state(&owner), before);
        }
        drop(opened);
        owner.close();
    }
}

#[test]
fn b5_literal_manifest_leaves_preserve_shells_faults_and_retirement() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let (resource, close_calls, resource_drops) = resource_fixture(None);
    let resource_alias = resource.clone();
    let (payload, saves, magic_drops) = tracked_magic_payload(None);
    let payload_alias = payload.clone();
    let identity = domain.vm.mint_ref_words(&[137, 0, 0x43]).unwrap();
    for fragment in [
        fragments.sealed_many_resources(resource, 2),
        fragments.sealed_many_magic(identity, payload, 2),
    ] {
        let shared = fragment.into_shared().unwrap();
        let group = shared.publish_roots().unwrap();
        drop(shared);
        let value = PersistentRoot::from_fragment_group(group, 0).unwrap();
        let forest = Arc::new(
            PersistentSemanticForest::from_persistent_binding_roots(
                persistent_small(7),
                value.clone(),
            )
            .unwrap(),
        );
        let area =
            crate::execution_word::persistent_map_store::persistent_literal_area_words(&forest)
                .unwrap()
                .unwrap();
        // Enclosing pair, tuple header/fields and two distinct magic shells.
        // Shared resource or magic payload ownership cannot merge the shells.
        assert_eq!(area, 3 + 3 + 3 + 3);
        let binding = PersistentRoot::from_persistent_term_value(
            value.fragment_root().unwrap().clone(),
            std::num::NonZeroUsize::new(usize::try_from(area).unwrap()),
            Some(Arc::clone(&forest)),
        );
        let source = Arc::clone(binding.persistent_term_source().unwrap());
        let count = NonZeroU32::new(u32::try_from(forest.literal_sources.len()).unwrap()).unwrap();
        let descriptors = forest
            .literal_sources
            .iter()
            .map(|selection| {
                Some(ResidentDescriptorInput::LiteralArea(
                    ResidentLiteralAreaDescriptor {
                        source: Arc::clone(&source),
                        selection: *selection,
                        first_slot: NonZeroU32::new(1).unwrap(),
                        slot_count: count,
                    },
                ))
            })
            .collect::<Vec<_>>()
            .into_boxed_slice();
        let owner = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young: FreshDirectInput::empty(),
                old: FreshDirectInput::empty(),
                resident_descriptors: descriptors,
                hamt_descriptors: Box::new([]),
                descriptor_capacity: count.get() as usize,
            },
        )
        .unwrap();
        let opened = LiveB5Source::open(&owner).unwrap();
        let root = opened
            .literal_projection_word(
                opened.core.cold[0].record.literal_area(),
                forest.literal_root_projection(1).unwrap(),
            )
            .unwrap();
        source.retire();
        let before = owner_projection_state(&owner);
        let resource_owners = resource_alias.strong_count();
        for copy_literals in [false, true] {
            let roots = [root, root];
            let traversal = trace_region_set_detach_cohort(
                &opened,
                &roots,
                RegionSetFragmentDetachFaultSelector::default(),
                copy_literals,
            )
            .unwrap();
            let failure = seal_region_set_detach_traversal(
                &owner,
                &domain.lease,
                &roots,
                traversal,
                RegionSetFragmentDetachFaultSelector::selected(
                    RegionSetFragmentDetachFaultPoint::AfterManifestOwnerClone(1),
                ),
            )
            .err()
            .unwrap();
            assert_eq!(failure, RegionSetFragmentDetachRejection::AllocationFailure);
            assert_eq!(owner_projection_state(&owner), before);
            assert_eq!(resource_alias.strong_count(), resource_owners);
            assert_eq!(resource_drops.load(Ordering::SeqCst), 0);
            assert_eq!(magic_drops.load(Ordering::SeqCst), 0);
            let traversal = trace_region_set_detach_cohort(
                &opened,
                &roots,
                RegionSetFragmentDetachFaultSelector::default(),
                copy_literals,
            )
            .unwrap();
            let detached = seal_region_set_detach_traversal(
                &owner,
                &domain.lease,
                &roots,
                traversal,
                RegionSetFragmentDetachFaultSelector::default(),
            )
            .unwrap();
            let occurrences = if copy_literals { 2 } else { 1 };
            assert_eq!(detached.report.copied_objects, 3 * occurrences);
            assert_eq!(detached.report.segment_live_words, 7 * occurrences);
            assert_eq!(detached.report.manifest_leases, 2 * occurrences);
            drop(detached);
            assert_eq!(owner_projection_state(&owner), before);
            assert_eq!(resource_alias.strong_count(), resource_owners);
        }
        drop(opened);
        owner.close();
    }
    assert_eq!(resource_alias.strong_count(), 1);
    assert_eq!(saves.load(Ordering::SeqCst), 0);
    assert_eq!(close_calls.load(Ordering::SeqCst), 0);
    assert_eq!(resource_drops.load(Ordering::SeqCst), 0);
    assert_eq!(magic_drops.load(Ordering::SeqCst), 0);
    drop(resource_alias);
    drop(payload_alias);
    assert_eq!(resource_drops.load(Ordering::SeqCst), 1);
    assert_eq!(magic_drops.load(Ordering::SeqCst), 1);
}

#[test]
fn b5_external_fun_copy_retains_heap_shell_through_import_and_collection() {
    let domain = Domain::new();
    let canonical_export = |carrier, arity| {
        let ResidentDescriptorInput::Fun(mut fun) = external_fun(arity) else {
            unreachable!()
        };
        fun.module = atom_registry::intern_atom(&Atom::known("literal_external_fun_module"));
        fun.function = atom_registry::intern_atom(&Atom::known("literal_external_fun_function"));
        fun.carrier = carrier;
        ResidentDescriptorInput::Fun(fun)
    };
    let original = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(canonical_export(FunCarrier::GlobalExport, 300)),
                Some(canonical_export(FunCarrier::GlobalExport, 300)),
                Some(canonical_export(FunCarrier::CopiedExternal, 300)),
                Some(canonical_export(FunCarrier::GlobalExport, 301)),
            ]
            .into_boxed_slice(),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 4,
        },
    )
    .unwrap();
    let root = external_word(1);
    let opened = LiveB5Source::open(&original).unwrap();
    assert_eq!(
        RegionSetTermRef {
            owner: &original,
            word: root,
            source: Some(&opened),
            _thread_bound: PhantomData
        }
        .shared_copy_words()
        .unwrap(),
        0
    );
    let global = |slot| RegionSetTermRef {
        owner: &original,
        word: external_word(slot),
        source: Some(&opened),
        _thread_bound: PhantomData,
    };
    assert!(global(1).same_tagged_word(&global(2)).unwrap());
    assert!(!global(1).same_tagged_word(&global(3)).unwrap());
    assert!(!global(3).same_tagged_word(&global(2)).unwrap());
    assert!(!global(1).same_tagged_word(&global(4)).unwrap());
    let before = owner_projection_state(&original);
    for copy_literals in [false, true] {
        let roots = [root, root];
        let traversal = trace_region_set_detach_cohort(
            &opened,
            &roots,
            RegionSetFragmentDetachFaultSelector::default(),
            copy_literals,
        )
        .unwrap();
        let detached = seal_region_set_detach_traversal(
            &original,
            &domain.lease,
            &roots,
            traversal,
            RegionSetFragmentDetachFaultSelector::default(),
        )
        .unwrap();
        assert_eq!(
            detached.report.copied_objects,
            if copy_literals { 2 } else { 1 }
        );
        assert_eq!(
            detached.report.segment_live_words,
            (if copy_literals { 2 } else { 1 }) * (FRAGMENT_FUN_METADATA_WORDS + 1)
        );
        let destination = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let transit = destination
            .prepare_fragment_heap_copy_transit(&domain.lease, detached.fragment)
            .unwrap();
        let imported = destination
            .install_fragment_copy(&domain.lease, Box::new([]), transit)
            .unwrap_or_else(|_| panic!("a copied fun retains its original shell placement"));
        let expected_words = if copy_literals { 4 } else { 0 };
        assert_eq!(imported.imported_allocation_words, expected_words);
        assert_eq!(
            imported.exported_roots[0] == imported.exported_roots[1],
            !copy_literals
        );
        let (heap, _, _) = imported
            .owner
            .heap_word_observation_for_roots(&domain.lease, &imported.exported_roots, None)
            .unwrap();
        assert_eq!(heap.young_words + heap.old_words, expected_words);
        let collected = imported
            .owner
            .collect_stopped(imported.exported_roots)
            .ok()
            .unwrap();
        let live = LiveB5Source::open(&collected.owner).unwrap();
        for root in &collected.roots {
            let DecodedExecutionWord::External(reference) = root.decode().unwrap() else {
                panic!("a fun remains cold")
            };
            let (_, _, record) = live
                .record_pointer(reference.owner_slot() as usize - 1)
                .unwrap();
            assert_eq!(
                record.fun().carrier,
                if copy_literals {
                    FunCarrier::CopiedExternal
                } else {
                    FunCarrier::GlobalExport
                }
            );
            let view = RegionSetTermRef {
                owner: &collected.owner,
                word: *root,
                source: Some(&live),
                _thread_bound: PhantomData,
            };
            assert_eq!(
                view.shared_copy_words().unwrap(),
                if copy_literals { 2 } else { 0 }
            );
        }
        let (heap, _, _) = collected
            .owner
            .heap_word_observation_for_roots(&domain.lease, &collected.roots, None)
            .unwrap();
        assert_eq!(heap.young_words + heap.old_words, expected_words);
        // A later ordinary copy preserves heap placement and runtime aliases.
        let repeated = [collected.roots[0], collected.roots[0]];
        let traversal = trace_region_set_detach_cohort(
            &live,
            &repeated,
            RegionSetFragmentDetachFaultSelector::default(),
            false,
        )
        .unwrap();
        let later = seal_region_set_detach_traversal(
            &collected.owner,
            &domain.lease,
            &repeated,
            traversal,
            RegionSetFragmentDetachFaultSelector::default(),
        )
        .unwrap();
        assert_eq!(later.report.copied_objects, 1);
        let terms = later
            .fragment
            .into_owned_roots()
            .unwrap()
            .into_terms()
            .collect::<Vec<_>>();
        let root = terms[0].clone_persistent_root_for_semantics();
        let crate::execution_word::persistent_map::PersistentRootProjection::Fragment {
            backing,
            resolved,
        } = root.project().unwrap()
        else {
            panic!("the detached fun owns its shell")
        };
        assert_eq!(
            backing.fun_projection(resolved).unwrap().carrier,
            if copy_literals {
                FunCarrier::CopiedExternal
            } else {
                FunCarrier::GlobalExport
            }
        );
        drop(live);
        collected.owner.close();
        assert_eq!(owner_projection_state(&original), before);
    }
    drop(opened);
    original.close();
}

#[test]
fn b5_original_local_fun_environment_keeps_aliases_and_retired_reads() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let (fragment, probe) = fragments.sealed_fun_with_aliased_tuple();
    let shared = fragment.into_shared().unwrap();
    let group = shared.publish_roots().unwrap();
    drop(shared);
    let value = PersistentRoot::from_fragment_group(group, 0).unwrap();
    let forest = Arc::new(
        PersistentSemanticForest::from_persistent_binding_roots(persistent_small(7), value.clone())
            .unwrap(),
    );
    // Independent fixture geometry: enclosing pair, local shell/environment,
    // and one original tuple shared by both environment fields. The complete
    // physical source also retains an unrelated exported root, not this area.
    let binding = PersistentRoot::from_persistent_term_value(
        value.fragment_root().unwrap().clone(),
        std::num::NonZeroUsize::new(3 + 4 + 3),
        Some(Arc::clone(&forest)),
    );
    let source = Arc::clone(binding.persistent_term_source().unwrap());
    let count = NonZeroU32::new(u32::try_from(forest.literal_sources.len()).unwrap()).unwrap();
    let descriptors = forest
        .literal_sources
        .iter()
        .map(|selection| {
            Some(ResidentDescriptorInput::LiteralArea(
                ResidentLiteralAreaDescriptor {
                    source: Arc::clone(&source),
                    selection: *selection,
                    first_slot: NonZeroU32::new(1).unwrap(),
                    slot_count: count,
                },
            ))
        })
        .collect::<Vec<_>>()
        .into_boxed_slice();
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: descriptors,
            hamt_descriptors: Box::new([]),
            descriptor_capacity: count.get() as usize,
        },
    )
    .unwrap();
    let opened = LiveB5Source::open(&owner).unwrap();
    let root = opened
        .literal_projection_word(
            opened.core.cold[0].record.literal_area(),
            forest.literal_root_projection(1).unwrap(),
        )
        .unwrap();
    drop((binding, value, forest));
    for retired in [false, true] {
        if retired {
            source.retire();
        }
        let view = RegionSetTermRef {
            owner: &owner,
            word: root,
            source: Some(&opened),
            _thread_bound: PhantomData,
        };
        let metadata = view.fun_metadata().unwrap().unwrap();
        assert_eq!(metadata.kind, FunKind::Local);
        assert_eq!(metadata.environment_len, 2);
        assert_eq!(metadata.arity, 2);
        assert_eq!(metadata.fun_label, 17);
        assert_eq!(
            metadata.new_uniq,
            Some(core::array::from_fn(|index| index as u8))
        );
        assert_eq!(view.callable_arity().unwrap(), Some(2));
        assert!(!view.is_binary_match_context().unwrap());
        assert_eq!(view.binary_match_position().unwrap(), None);
        let mut environment = [ExecutionWord::nil(); 2];
        assert!(
            owner
                .project_owner_fun_environment_into(root, &mut environment)
                .unwrap()
        );
        assert_eq!(environment[0], environment[1]);
        let child = RegionSetTermRef {
            owner: &owner,
            word: environment[0],
            source: Some(&opened),
            _thread_bound: PhantomData,
        };
        assert_eq!(child.tuple_arity().unwrap(), Some(2));
        assert_eq!(
            child
                .with_tuple_element(0, |field| field.as_small())
                .unwrap(),
            Some(Some(41))
        );
        let sentinel = ExecutionWord::small(99).unwrap();
        let mut wrong = [sentinel];
        assert_eq!(
            owner.project_owner_fun_environment_into(root, &mut wrong),
            Err(RegionSetTermProjectionRejection::TraversalControlMismatch)
        );
        assert_eq!(wrong, [sentinel]);
        assert_eq!(
            owner.project_owner_fun_environment_element_into(root, 2, &mut wrong[0]),
            Err(
                RegionSetFunEnvironmentProjectionRejection::IndexOutOfBounds {
                    index: 2,
                    environment_len: 2
                }
            )
        );
        assert_eq!(wrong, [sentinel]);
        assert!(
            owner
                .project_owner_fun_environment_element_into(root, 1, &mut wrong[0])
                .unwrap()
        );
        assert_eq!(wrong[0], environment[1]);
        let loan = RegionSetTermReadLoan {
            owner: &owner,
            geometry: None,
            source: std::cell::OnceCell::new(),
            _thread_bound: PhantomData,
        };
        assert_eq!(
            loan.etf_encode_fun_child(root, 0).unwrap(),
            Some(environment[0])
        );
    }
    let before = owner_projection_state(&owner);
    for copy_literals in [false, true] {
        let roots = [root, root];
        let traversal = trace_region_set_detach_cohort(
            &opened,
            &roots,
            RegionSetFragmentDetachFaultSelector::default(),
            copy_literals,
        )
        .unwrap();
        let detached = seal_region_set_detach_traversal(
            &owner,
            &domain.lease,
            &roots,
            traversal,
            RegionSetFragmentDetachFaultSelector::default(),
        )
        .unwrap();
        assert_eq!(
            detached.report.copied_objects,
            if copy_literals { 6 } else { 2 }
        );
        assert_eq!(
            detached.report.segment_live_words,
            if copy_literals { 46 } else { 20 }
        );
        assert_eq!(detached.report.manifest_leases, 0);
        let destination = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let transit = destination
            .prepare_fragment_heap_copy_transit(&domain.lease, detached.fragment)
            .unwrap();
        let imported = destination
            .install_fragment_copy(&domain.lease, Box::new([]), transit)
            .unwrap_or_else(|_| panic!("original fun fields install through the actual writer"));
        assert_eq!(
            imported.imported_allocation_words,
            if copy_literals { 20 } else { 7 }
        );
        let mut first = [ExecutionWord::nil(); 2];
        let mut second = first;
        imported
            .owner
            .project_owner_fun_environment_into(imported.exported_roots[0], &mut first)
            .unwrap();
        imported
            .owner
            .project_owner_fun_environment_into(imported.exported_roots[1], &mut second)
            .unwrap();
        assert_eq!(first[0] == first[1], !copy_literals);
        assert_eq!(first == second, !copy_literals);
        let (heap, _, _) = imported
            .owner
            .heap_word_observation_for_roots(&domain.lease, &imported.exported_roots, None)
            .unwrap();
        assert_eq!(
            heap.young_words + heap.old_words,
            if copy_literals { 20 } else { 7 }
        );
        imported.owner.close();
        assert_eq!(owner_projection_state(&owner), before);
    }
    drop(opened);
    owner.close();
    assert!(probe.upgrade().is_some());
    drop(source);
    assert!(probe.upgrade().is_none());
}

#[test]
fn b5_borrowed_original_detach_keeps_provenance_and_occurrence_aliases() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let (fragment, probe) = fragments.sealed_fun_with_aliased_tuple();
    let shared = fragment.into_shared().unwrap();
    let group = shared.publish_roots().unwrap();
    drop(shared);
    let value = PersistentRoot::from_fragment_group(group, 0).unwrap();
    let ordinary = Arc::new(
        PersistentSemanticForest::from_persistent_binding_roots(persistent_small(7), value.clone())
            .unwrap(),
    );
    let binding = PersistentRoot::from_persistent_term_value(
        value.fragment_root().unwrap().clone(),
        std::num::NonZeroUsize::new(10),
        Some(Arc::clone(&ordinary)),
    );
    let inherited = PersistentSemanticForest::from_persistent_binding_roots(
        persistent_small(7),
        binding.clone(),
    )
    .unwrap();
    for (forest, literal) in [(&*ordinary, false), (&inherited, true)] {
        let source = RegionSetDetachSource::Original(forest);
        let root = source
            .original_projection(forest.literal_root_projection(1).unwrap())
            .unwrap();
        let roots = [root, root];
        let traversal = trace_region_set_detach_source(
            capture_allocator(),
            source,
            roots.iter().copied(),
            RegionSetFragmentDetachFaultSelector::default(),
            true,
            None,
        )
        .unwrap();
        assert_eq!(traversal.nodes.len(), 2);
        assert_eq!(source.is_literal(&traversal.nodes[0]).unwrap(), literal);
        let detached = seal_region_set_detach_borrowed_source(
            source,
            RegionSetDetachPublication::Resident(&domain.lease),
            roots.iter().copied(),
            traversal,
            RegionSetFragmentDetachFaultSelector::default(),
        )
        .unwrap();
        assert_eq!(detached.report.copied_objects, if literal { 6 } else { 2 });
        assert_eq!(
            detached.report.segment_live_words,
            if literal { 46 } else { 20 }
        );
        assert_eq!(detached.report.manifest_leases, 0);
        let destination = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let transit = destination
            .prepare_fragment_heap_copy_transit(&domain.lease, detached.fragment)
            .unwrap();
        let imported = destination
            .install_fragment_copy(&domain.lease, Box::new([]), transit)
            .unwrap_or_else(|_| panic!("borrowed originals install through the existing writer"));
        assert_eq!(
            imported.imported_allocation_words,
            if literal { 20 } else { 7 }
        );
        let mut first = [ExecutionWord::nil(); 2];
        let mut second = first;
        imported
            .owner
            .project_owner_fun_environment_into(imported.exported_roots[0], &mut first)
            .unwrap();
        imported
            .owner
            .project_owner_fun_environment_into(imported.exported_roots[1], &mut second)
            .unwrap();
        assert_eq!(first[0] == first[1], !literal);
        assert_eq!(first == second, !literal);
        imported.owner.close();
    }
    drop(inherited);
    drop(binding);
    drop(ordinary);
    drop(value);
    assert!(probe.upgrade().is_none());
}
