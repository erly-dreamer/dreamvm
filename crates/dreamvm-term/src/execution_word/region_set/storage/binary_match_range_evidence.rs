use super::*;

struct TestDomain {
    _runtime_owner: crate::VmIdentityRuntimeOwner,
    owner: super::super::super::term_domain::TermDomainOwner,
    lease: SchedulerTermLease,
}

impl TestDomain {
    fn new() -> Self {
        let runtime_owner = crate::VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
        let (owner, lease) = runtime_owner.claim_term_domain_owner().unwrap();
        Self {
            _runtime_owner: runtime_owner,
            owner,
            lease,
        }
    }
}

impl Drop for TestDomain {
    fn drop(&mut self) {
        self.owner.begin_close();
    }
}

struct TestNativeAllocation {
    bytes: Box<[u8]>,
    reference: Ref,
    drops: Arc<std::sync::atomic::AtomicUsize>,
}

impl crate::NativeResourceAllocationManifest for TestNativeAllocation {
    fn orig_size_bytes(&self) -> usize {
        88
    }

    fn reference(&self) -> &Ref {
        &self.reference
    }

    fn value_type_id(&self) -> core::any::TypeId {
        core::any::TypeId::of::<Self>()
    }

    fn as_any(&self) -> &dyn core::any::Any {
        self
    }
}

impl Drop for TestNativeAllocation {
    fn drop(&mut self) {
        self.drops.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

#[derive(Debug, PartialEq, Eq)]
struct BinarySnapshot {
    kind: ObjectKind,
    bit_len: u64,
    value_bytes: Vec<u8>,
    backing_bit_start: Option<u64>,
    accessible_bytes: Option<usize>,
    retained_byte_charge: Option<usize>,
    root_identity: Option<usize>,
}

fn expected_bits(bytes: &[u8], bit_start: u64, bit_len: u64) -> Vec<u8> {
    let mut result = vec![0_u8; usize::try_from(bit_len.div_ceil(8)).unwrap()];
    for output_bit in 0..bit_len {
        let input_bit = bit_start + output_bit;
        let bit = (bytes[usize::try_from(input_bit / 8).unwrap()] >> (7 - input_bit % 8)) & 1;
        result[usize::try_from(output_bit / 8).unwrap()] |= bit << (7 - output_bit % 8);
    }
    result
}

fn binary_snapshot(owner: &RegionSetOwner, root: ExecutionWord) -> BinarySnapshot {
    let source = LiveB5Source::open(owner).unwrap();
    let DecodedExecutionWord::Direct(reference) = root.decode().unwrap() else {
        panic!("the binary evidence root must stay direct")
    };
    let (space, index, kind) = source
        .direct_coordinate(reference, RelocationWordLocation::Root(0))
        .unwrap();
    assert_eq!(kind, DirectKind::Boxed);
    let header = match source.word(space, index).unwrap().decode_control().unwrap() {
        ObjectStorageControl::Header(header) => header,
        _ => panic!("the binary evidence root must start with a header"),
    };
    let window = source.validate_binary_window(space, index, header).unwrap();
    match window.lease {
        None => {
            let byte_len = usize::try_from(window.bit_len.div_ceil(8)).unwrap();
            let data_words = byte_len.div_ceil(BEAM_WORD_BYTES);
            let mut bytes = Vec::with_capacity(data_words * BEAM_WORD_BYTES);
            for data_index in 0..data_words {
                bytes.extend_from_slice(
                    &source
                        .word(space, index + 3 + data_index)
                        .unwrap()
                        .raw()
                        .to_be_bytes(),
                );
            }
            bytes.truncate(byte_len);
            BinarySnapshot {
                kind: header.kind(),
                bit_len: window.bit_len,
                value_bytes: bytes,
                backing_bit_start: None,
                accessible_bytes: None,
                retained_byte_charge: None,
                root_identity: None,
            }
        }
        Some(lease) => {
            let (_, plan, record) = source.record_pointer(lease.slot_index).unwrap();
            assert_eq!(plan.kind, DescriptorRecordKind::ResidentBinaryLease);
            let descriptor = record.binary_lease();
            let bit_start = window.bit_start.unwrap();
            BinarySnapshot {
                kind: header.kind(),
                bit_len: window.bit_len,
                value_bytes: expected_bits(
                    descriptor.owner().accessible_bytes(),
                    bit_start,
                    window.bit_len,
                ),
                backing_bit_start: Some(bit_start),
                accessible_bytes: Some(descriptor.owner().accessible_bytes().len()),
                retained_byte_charge: Some(descriptor.owner().retained_byte_charge()),
                root_identity: Some(descriptor.owner().root_identity()),
            }
        }
    }
}

fn install_prepared_binary(
    domain: &TestDomain,
    owner: &mut RegionSetOwner,
    bytes: Vec<u8>,
) -> RegionSetTermBuildCommit {
    let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let binary = builder.binary(OwnedBinaryBytes::from_vec(bytes))?;
        builder.select_result(binary)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap()
}

fn install_native_binary(
    domain: &TestDomain,
    owner: &mut RegionSetOwner,
    lease: NativeResourceBinaryLease,
) -> RegionSetTermBuildCommit {
    let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let binary = builder.native_resource_binary(lease)?;
        builder.select_result(binary)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap()
}

fn prepare_range(
    owner: &RegionSetOwner,
    source_root: ExecutionWord,
    bit_start: u64,
    bit_len: u64,
) -> (
    PreparedResidentBinaryMatchSource,
    PreparedResidentBinaryMatchValue,
) {
    let mut source = owner
        .with_owner_term_ref(source_root, |source| {
            source.prepare_binary_match_source().unwrap().unwrap()
        })
        .unwrap();
    assert!(source.set_bit_position(bit_start));
    let value = source.get_binary(bit_len, false).unwrap();
    (source, value)
}

fn install_range(
    domain: &TestDomain,
    owner: &mut RegionSetOwner,
    source_root: ExecutionWord,
    source_young_binary_words: usize,
    bit_start: u64,
    bit_len: u64,
) -> RegionSetTermBuildCommit {
    let (source, value) = prepare_range(owner, source_root, bit_start, bit_len);
    let plan = PreparedTermBuildPlan::build(0, move |builder, roots| {
        assert!(roots.is_empty());
        let binary = builder.binary_match_value(&source, &value)?;
        builder.select_result(binary)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([])).unwrap(),
    )
    .unwrap();
    owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([source_root]),
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: source_young_binary_words,
                old_binary_words: 0,
            },
            plan,
        )
        .unwrap()
}

// OTP 29.0.5 `erts_build_sub_bitstring` in erl_bits.c copies through
// ERL_ONHEAP_BITS_LIMIT and keeps the original BinRef above that boundary.
#[test]
fn unaligned_match_ranges_copy_through_512_bits_and_retain_prepared_root_above_it() {
    let source_bytes = (0_usize..1_024)
        .map(|index| (index.wrapping_mul(37).wrapping_add(11) & 0xff) as u8)
        .collect::<Vec<_>>();
    for (bit_start, bit_len, expected_kind, expected_lease, expected_accessible) in [
        (5, 511, ObjectKind::BitBinary, false, None),
        (5, 512, ObjectKind::Binary, false, None),
        (5, 513, ObjectKind::BitBinary, true, Some(1_024)),
        (8, 520, ObjectKind::Binary, true, Some(1_024)),
        (5, 520, ObjectKind::Binary, true, Some(1_024)),
    ] {
        let domain = TestDomain::new();
        let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let source = install_prepared_binary(&domain, &mut owner, source_bytes.clone());
        let source_snapshot = binary_snapshot(&owner, source.exported_root);
        let source_identity = source_snapshot.root_identity.unwrap();
        assert_eq!(source_snapshot.retained_byte_charge, Some(1_024));
        assert_eq!(source.replacement_young_binary_words, 128);

        let range = install_range(
            &domain,
            &mut owner,
            source.exported_root,
            source.replacement_young_binary_words,
            bit_start,
            bit_len,
        );
        let result = binary_snapshot(&owner, range.exported_root);
        assert_eq!(result.kind, expected_kind);
        assert_eq!(result.bit_len, bit_len);
        assert_eq!(
            result.value_bytes,
            expected_bits(&source_bytes, bit_start, bit_len)
        );
        assert_eq!(result.root_identity.is_some(), expected_lease);
        assert_eq!(result.accessible_bytes, expected_accessible);
        if expected_lease {
            assert_eq!(result.root_identity, Some(source_identity));
            assert_eq!(result.retained_byte_charge, Some(1_024));
            assert_eq!(result.backing_bit_start, Some(bit_start));
        }

        let collected = owner
            .collect_stopped(Box::new([range.exported_root]))
            .ok()
            .expect("the exact range root must survive stopped collection");
        assert_eq!(
            collected.report.reachable_descriptors,
            usize::from(expected_lease)
        );
        assert_eq!(
            collected.report.binary_vheap.young_words,
            if expected_lease { 128 } else { 0 }
        );
        assert_eq!(
            collected.report.binary_vheap.young_leases,
            usize::from(expected_lease)
        );
        let relocated = binary_snapshot(&collected.owner, collected.roots[0]);
        assert_eq!(relocated, result);
        collected.owner.close();
    }
}

#[test]
fn ordinary_existing_owner_repack_preserves_exact_arc_root_and_charge() {
    let root: Arc<[u8]> = vec![0x39; 1_024].into();
    let root_identity = root.as_ptr() as usize;
    let owner = BinaryOwnerLease::try_from_storage(BinaryStorage::ordinary(Arc::clone(&root)))
        .ok()
        .expect("a large ordinary binary must admit one selected owner lease");
    assert_eq!(owner.root_identity(), root_identity);
    assert_eq!(owner.retained_byte_charge(), 1_024);

    let repacked = owner
        .read()
        .try_repacked_retaining_root(vec![0xa5; 65])
        .ok()
        .expect("an above-threshold canonical payload must retain the ordinary root");
    assert_eq!(repacked.root_identity(), root_identity);
    assert_eq!(repacked.retained_byte_charge(), 1_024);
    assert_eq!(repacked.accessible_bytes(), &[0xa5; 65]);
}

#[test]
fn nested_unaligned_match_ranges_keep_one_existing_native_root_until_final_drop() {
    let domain = TestDomain::new();
    let source_bytes = (0_usize..1_024)
        .map(|index| (index.wrapping_mul(29).wrapping_add(7) & 0xff) as u8)
        .collect::<Vec<_>>();
    let drops = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let allocation =
        crate::NativeResourceAllocationLease::from_manifest(Arc::new(TestNativeAllocation {
            bytes: source_bytes.clone().into_boxed_slice(),
            reference: Ref::external(
                erly_symbols::Ref::new(Atom::known("nonode@nohost"), 0, &[91, 0, 0]).unwrap(),
            ),
            drops: Arc::clone(&drops),
        }));
    let weak = allocation.downgrade();
    let lease = NativeResourceBinaryLease::from_selector(allocation, |manifest| {
        &manifest
            .as_any()
            .downcast_ref::<TestNativeAllocation>()
            .unwrap()
            .bytes
    });
    let binary_owner =
        BinaryOwnerLease::try_from_storage(BinaryStorage::native_resource(lease.clone()))
            .ok()
            .unwrap();
    assert_eq!(binary_owner.retained_byte_charge(), 1_024);
    assert_eq!(binary_owner.referenced_byte_size(), 88);
    assert_eq!(binary_owner.refc_info().size, 88);
    let repacked = binary_owner
        .read()
        .try_repacked_retaining_root(vec![0xa5; 65])
        .ok()
        .unwrap();
    assert_eq!(repacked.retained_byte_charge(), 1_024);
    assert_eq!(repacked.referenced_byte_size(), 88);
    assert_eq!(repacked.refc_info().size, 88);
    drop(repacked);
    let descriptor = ResidentBinaryLeaseDescriptor::from_validated_owner(
        BinaryLeaseGeneration::Young,
        binary_owner,
    );
    assert_eq!(descriptor.retained_words(), 128);
    assert_eq!(descriptor.policy_charge_words(), 11);
    assert_eq!(descriptor.policy_credited_words, 11);
    drop(descriptor);
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let source = install_native_binary(&domain, &mut owner, lease);
    let original = binary_snapshot(&owner, source.exported_root);
    let original_identity = original.root_identity.unwrap();
    assert_eq!(original.retained_byte_charge, Some(1_024));

    let first = install_range(
        &domain,
        &mut owner,
        source.exported_root,
        source.replacement_young_binary_words,
        5,
        1_600,
    );
    let first_snapshot = binary_snapshot(&owner, first.exported_root);
    assert_eq!(first_snapshot.backing_bit_start, Some(5));
    assert_eq!(first_snapshot.accessible_bytes, Some(1_024));
    assert_eq!(first_snapshot.retained_byte_charge, Some(1_024));
    assert_eq!(first_snapshot.root_identity, Some(original_identity));

    let collected = owner
        .collect_stopped(Box::new([first.exported_root]))
        .ok()
        .expect("the first range root must survive stopped collection");
    owner = collected.owner;
    let first_root = collected.roots[0];
    assert_eq!(binary_snapshot(&owner, first_root), first_snapshot);

    let second = install_range(&domain, &mut owner, first_root, 11, 3, 520);
    let second_snapshot = binary_snapshot(&owner, second.exported_root);
    assert_eq!(second_snapshot.backing_bit_start, Some(8));
    assert_eq!(second_snapshot.accessible_bytes, Some(1_024));
    assert_eq!(second_snapshot.retained_byte_charge, Some(1_024));
    assert_eq!(second_snapshot.root_identity, Some(original_identity));
    assert_eq!(
        second_snapshot.value_bytes,
        expected_bits(&first_snapshot.value_bytes, 3, 520)
    );

    let collected = owner
        .collect_stopped(Box::new([second.exported_root]))
        .ok()
        .expect("the nested range root must survive stopped collection");
    assert_eq!(collected.report.reachable_descriptors, 1);
    assert_eq!(collected.report.binary_vheap.young_words, 128);
    assert_eq!(collected.report.binary_vheap.young_leases, 1);
    assert_eq!(
        binary_snapshot(&collected.owner, collected.roots[0]),
        second_snapshot
    );
    assert!(weak.upgrade().is_some());
    assert_eq!(drops.load(std::sync::atomic::Ordering::SeqCst), 0);
    collected.owner.close();
    assert!(weak.upgrade().is_none());
    assert_eq!(drops.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[test]
fn range_plan_owner_allocation_fault_preserves_source_and_retry_authority() {
    let domain = TestDomain::new();
    let source_bytes = vec![0x5a; 1_024];
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let source = install_prepared_binary(&domain, &mut owner, source_bytes.clone());
    let before = binary_snapshot(&owner, source.exported_root);
    let (match_source, value) = prepare_range(&owner, source.exported_root, 5, 520);

    arm_prepared_owner_allocation_fault();
    let rejected = PreparedTermBuildPlan::build(0, move |builder, roots| {
        assert!(roots.is_empty());
        let binary = builder.binary_match_value(&match_source, &value)?;
        // The retained match range shares its original owner. Exercise a real
        // new-owner refusal after staging that range in the same build plan.
        let _ =
            builder.bitstring(OwnedBitstringBytes::try_from_vec(vec![0x5a; 65], 520).unwrap())?;
        builder.select_result(binary)
    });
    assert!(matches!(
        rejected,
        Err(RegionSetTermBuildRejection::Allocation)
    ));
    assert_eq!(binary_snapshot(&owner, source.exported_root), before);

    let retry = install_range(
        &domain,
        &mut owner,
        source.exported_root,
        source.replacement_young_binary_words,
        5,
        520,
    );
    let retried = binary_snapshot(&owner, retry.exported_root);
    assert_eq!(retried.value_bytes, expected_bits(&source_bytes, 5, 520));
    assert_eq!(retried.root_identity, before.root_identity);
    assert_eq!(retried.retained_byte_charge, Some(1_024));
    owner.close();
}

#[test]
fn source_rooted_match_view_keeps_one_carrier_through_collection_and_final_drop() {
    let domain = TestDomain::new();
    let bytes = (0usize..1024).map(|i| (i % 256) as u8).collect::<Vec<_>>();
    let drops = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let allocation =
        crate::NativeResourceAllocationLease::from_manifest(Arc::new(TestNativeAllocation {
            bytes: bytes.clone().into_boxed_slice(),
            reference: Ref::external(
                erly_symbols::Ref::new(Atom::known("nonode@nohost"), 0, &[92, 0, 0]).unwrap(),
            ),
            drops: Arc::clone(&drops),
        }));
    let weak = allocation.downgrade();
    let lease = NativeResourceBinaryLease::from_selector(allocation, |manifest| {
        &manifest
            .as_any()
            .downcast_ref::<TestNativeAllocation>()
            .unwrap()
            .bytes
    });
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let original = install_native_binary(&domain, &mut owner, lease);
    let assert_native_lease = |owner: &RegionSetOwner, generation| {
        let leases: Vec<_> = owner
            .core
            .as_ref()
            .unwrap()
            .cold
            .iter()
            .filter(|slot| slot.record.kind() == DescriptorRecordKind::ResidentBinaryLease)
            .collect();
        assert_eq!(leases.len(), 1);
        let record = &leases[0].record;
        assert!(matches!(record, ColdRecord::BinaryLease(_)));
        assert_eq!(record.boxed_requested_bytes(), 0);
        let lease = record.binary_lease();
        assert_eq!(lease.owner().retained_byte_charge(), 1024);
        assert_eq!(lease.owner().referenced_byte_size(), 88);
        assert_eq!(lease.policy_charge_words(), 11);
        assert_eq!(lease.policy_credited_words(), 11);
        assert_eq!(lease.generation(), generation);
    };
    assert_native_lease(&owner, BinaryLeaseGeneration::Young);
    let identity = binary_snapshot(&owner, original.exported_root).root_identity;
    // An unaligned bitstring above the inline limit must retain its carrier.
    let (source, value) = prepare_range(&owner, original.exported_root, 5, 513);
    let plan = PreparedTermBuildPlan::build(1, move |builder, roots| {
        let view = builder.binary_match_value_from_root(
            roots
                .get(0)
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            &source,
            &value,
        )?;
        builder.select_result(view)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([0])).unwrap(),
    )
    .unwrap();
    let view = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([original.exported_root]),
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: original.replacement_young_binary_words,
                old_binary_words: 0,
            },
            plan,
        )
        .unwrap();
    let expected = binary_snapshot(&owner, view.exported_root);
    assert_eq!(expected.root_identity, identity);
    assert_eq!(expected.value_bytes, expected_bits(&bytes, 5, 513));
    assert_eq!(
        view.replacement_young_binary_words,
        original.replacement_young_binary_words
    );
    // Remove the original public root. Only the view's traced edge keeps it alive.
    let survived = owner
        .collect_stopped_for(
            &domain.lease,
            Box::new([view.exported_root]),
            B5CollectionMode::Minor,
            None,
        )
        .ok()
        .expect("the view must trace its sole immutable carrier");
    assert_native_lease(&survived.owner, BinaryLeaseGeneration::Young);
    assert_eq!(survived.report.binary_vheap.young_leases, 1);
    assert_eq!(survived.report.binary_vheap.old_leases, 0);
    assert_eq!(survived.report.binary_vheap.young_words, 128);
    assert_eq!(
        binary_snapshot(&survived.owner, survived.roots[0]),
        expected
    );
    let promoted = survived
        .owner
        .collect_stopped_for(&domain.lease, survived.roots, B5CollectionMode::Minor, None)
        .ok()
        .expect("the same carrier promotes only after surviving a previous collection");
    assert_native_lease(&promoted.owner, BinaryLeaseGeneration::Old);
    assert_eq!(promoted.report.binary_vheap.young_leases, 0);
    assert_eq!(promoted.report.binary_vheap.old_leases, 1);
    assert_eq!(promoted.report.binary_vheap.old_words, 128);
    assert_eq!(
        binary_snapshot(&promoted.owner, promoted.roots[0]),
        expected
    );
    let collected = promoted
        .owner
        .collect_stopped_for(&domain.lease, promoted.roots, B5CollectionMode::Full, None)
        .ok()
        .expect("full collection must rewrite the view source edge");
    assert_native_lease(&collected.owner, BinaryLeaseGeneration::Young);
    assert_eq!(collected.report.binary_vheap.young_leases, 1);
    assert_eq!(collected.report.binary_vheap.young_words, 128);
    assert_eq!(collected.report.binary_vheap.old_leases, 0);
    assert_eq!(
        binary_snapshot(&collected.owner, collected.roots[0]),
        expected
    );
    assert!(weak.upgrade().is_some());
    assert_eq!(drops.load(std::sync::atomic::Ordering::SeqCst), 0);
    collected.owner.close();
    assert!(weak.upgrade().is_none());
    assert_eq!(drops.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[test]
fn source_rooted_match_view_rejects_a_different_same_sized_carrier() {
    let domain = TestDomain::new();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let first = install_prepared_binary(&domain, &mut owner, vec![0x55; 1024]);
    let second_plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let binary = builder.binary(OwnedBinaryBytes::from_vec(vec![0xaa; 1024]))?;
        builder.select_result(binary)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([])).unwrap(),
    )
    .unwrap();
    let second = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([first.exported_root]),
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: first.replacement_young_binary_words,
                old_binary_words: 0,
            },
            second_plan,
        )
        .unwrap();
    let first_root = second
        .rewritten_existing_roots
        .as_ref()
        .map_or(first.exported_root, |roots| roots[0]);
    let first_before = binary_snapshot(&owner, first_root);
    let second_before = binary_snapshot(&owner, second.exported_root);
    assert_ne!(first_before.root_identity, second_before.root_identity);
    let (source, value) = prepare_range(&owner, first_root, 5, 513);
    // The prepared cursor belongs to the first carrier, but the build role
    // deliberately selects the equally sized second carrier.
    let wrong_plan = PreparedTermBuildPlan::build(1, move |builder, roots| {
        let view = builder.binary_match_value_from_root(
            roots
                .get(0)
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            &source,
            &value,
        )?;
        builder.select_result(view)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(2, Box::new([1])).unwrap(),
    )
    .unwrap();
    let before_young = LiveB5Source::open(&owner).unwrap().descriptor.young_len;
    let before_cold = LiveB5Source::open(&owner).unwrap().descriptor.cold_len;
    let rejected = owner.install_prepared_term_build(
        &domain.lease,
        Box::new([first_root, second.exported_root]),
        RegionSetFragmentInstallVHeapBase {
            young_binary_words: second.replacement_young_binary_words,
            old_binary_words: 0,
        },
        wrong_plan,
    );
    assert!(matches!(
        rejected,
        Err(RegionSetTermBuildRejection::InvalidBuiltTerm)
    ));
    assert_eq!(
        LiveB5Source::open(&owner).unwrap().descriptor.young_len,
        before_young
    );
    assert_eq!(
        LiveB5Source::open(&owner).unwrap().descriptor.cold_len,
        before_cold
    );
    assert_eq!(binary_snapshot(&owner, first_root), first_before);
    assert_eq!(binary_snapshot(&owner, second.exported_root), second_before);
    owner.close();
}
