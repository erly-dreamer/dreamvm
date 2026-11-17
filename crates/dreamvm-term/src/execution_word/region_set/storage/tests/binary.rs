//! Binary build and match tests.

use super::*;

#[test]
fn retained_heap_binary_cursor_keeps_payload_for_rollback_and_retry() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::new_with_capacity(&domain.lease, 128, 4).unwrap();
    let mut bytes = vec![0x73; 1024];
    let pointer = bytes.as_ptr();
    let retained = RetainedBinaryRange::try_from_prepared_bytes_in_place(&mut bytes).unwrap();
    let mut state = RegionSetSegmentState::default();
    let root = {
        let mut segment = owner.open_segment(&mut state);
        let mut cursor = segment.open_young_cursor().unwrap().unwrap();
        assert!(cursor.ensure_capacity(usize::MAX, 1).is_err());
        assert!(matches!(
            cursor.ensure_capacity(6, usize::MAX),
            Err(YoungAllocError::OutOfSpace { .. })
        ));
        let first = cursor.alloc_retained_heap_binary(&retained).unwrap();
        cursor
            .with_term_ref(first, |term| {
                term.with_binary_bytes(|bytes| assert_eq!(bytes.as_ptr(), pointer))
                    .unwrap()
                    .unwrap();
            })
            .unwrap();
        drop(cursor);
        assert_eq!(retained.bytes().as_ptr(), pointer);
        let mut cursor = segment.open_young_cursor().unwrap().unwrap();
        let root = cursor.alloc_retained_heap_binary(&retained).unwrap();
        assert_eq!(cursor.allocation_report().allocation_words, 8);
        cursor.commit().unwrap();
        root
    };
    owner
        .with_owner_term_ref(root, |term| {
            term.with_binary_bytes(|bytes| {
                assert_eq!(bytes.as_ptr(), pointer);
                assert_eq!(bytes, &[0x73; 1024]);
            })
            .unwrap()
            .unwrap();
        })
        .unwrap();
    assert_heap_stock_matches_census(&owner);
}

#[test]
fn retained_binary_input_survives_collection_and_source_close() {
    let domain = Domain::new();
    for len in [0_usize, 2, 64, 65, 1024] {
        let expected = (0..len).map(|index| index as u8).collect::<Vec<_>>();
        let mut young = FreshDirectInput::empty();
        young.capacity = 256;
        let mut owner = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young,
                old: FreshDirectInput::empty(),
                resident_descriptors: Box::new([]),
                descriptor_capacity: 8,
            },
        )
        .unwrap();
        let mut state = RegionSetSegmentState::default();
        let root = {
            let mut segment = owner.open_segment(&mut state);
            build_young(&mut segment, |cursor| cursor.alloc_heap_binary(&expected))
                .unwrap()
                .unwrap()
        };
        let input = owner
            .with_owner_term_ref(root, |term| {
                assert!(term.retain_binary_input(len.saturating_sub(1))?.is_none() || len == 0);
                let input = term.retain_binary_input(1024)?.unwrap();
                if len > 64 {
                    assert_eq!(
                        input.as_bytes().as_ptr(),
                        term.with_binary_bytes(|bytes| bytes.as_ptr())?.unwrap(),
                        "leased input retains the original allocation without copying"
                    );
                }
                Ok::<_, RegionSetTermProjectionRejection>(input)
            })
            .unwrap()
            .unwrap();
        assert_eq!(input.as_bytes(), expected);
        owner
            .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Full, &mut [])
            .unwrap();
        owner.close();
        assert_eq!(
            input.as_bytes(),
            expected,
            "retained bytes outlive the original heap"
        );
    }
}

#[test]
fn retained_binary_input_declines_unaligned_window_without_normalization() {
    let domain = Domain::new();
    let mut young = FreshDirectInput::empty();
    append_direct_object(
        &mut young,
        leased_binary_words(
            ObjectKind::Binary,
            3,
            1024,
            1,
            DescriptorSlotGeneration::INITIAL,
        ),
    );
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young,
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([Some(binary_lease(
                BinaryLeaseGeneration::Young,
                Arc::from(vec![0x5a; 256]),
            ))]),
            descriptor_capacity: 1,
        },
    )
    .unwrap();
    let root = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let before = owner_projection_state(&owner);
    assert!(
        owner
            .with_owner_term_ref(root, |term| term.retain_binary_input(1024))
            .unwrap()
            .unwrap()
            .is_none()
    );
    assert_eq!(owner_projection_state(&owner), before);
    owner.close();
}

#[test]
fn literal_area_aligned_byte_copy_rejects_partial_byte_extents() {
    let domain = Domain::new();
    let cases = [
        (EtfTerm::Binary(Vec::new()), Some(Vec::new())),
        (EtfTerm::Binary(vec![0xa5, 0x12]), Some(vec![0xa5, 0x12])),
        (EtfTerm::Binary(vec![0x69; 9]), Some(vec![0x69; 9])),
        (EtfTerm::Binary(vec![0x69; 64]), Some(vec![0x69; 64])),
        (EtfTerm::Binary(vec![0x69; 65]), Some(vec![0x69; 65])),
        (EtfTerm::Binary(vec![0x69; 128]), Some(vec![0x69; 128])),
        (
            EtfTerm::BitBinary(erly_etf::BitBinary::new(vec![0x80], 1).unwrap()),
            None,
        ),
        (
            EtfTerm::BitBinary(erly_etf::BitBinary::new(vec![0xfe], 7).unwrap()),
            None,
        ),
        (
            EtfTerm::BitBinary(erly_etf::BitBinary::new(vec![0xa5, 0x80], 1).unwrap()),
            None,
        ),
    ];
    let inputs = cases
        .iter()
        .map(|(value, _)| ModuleLiteralInput::etf(value))
        .collect::<Vec<_>>();
    let cohort = domain
        .lease
        .activate_module_literal_image(&inputs, module_literal_activation_identity(), |atom| {
            Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom))
        })
        .unwrap();
    cohort.enable_literal_area_admission_for_test();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let roles = (0..cases.len()).collect::<Vec<_>>();
    let commit = owner
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([]),
            prepare_module_literal_batch(&cohort, &roles, &domain.lease),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    for (root, (literal, expected)) in commit.exported_roots.iter().zip(&cases) {
        let DecodedExecutionWord::External(reference) = root.decode().unwrap() else {
            panic!("the byte-copy source must retain its literal area: {literal:?}");
        };
        LiveB5Source::open(&owner)
            .unwrap()
            .literal_area_binding(reference, RelocationWordLocation::Root(0))
            .unwrap();
        let retained = owner
            .with_owner_term_ref(*root, |term| term.retain_binary_input(1024))
            .unwrap()
            .unwrap();
        assert_eq!(
            retained.as_ref().map(|input| input.as_bytes()),
            expected.as_deref()
        );
        owner
            .with_owner_term_ref(*root, |term| {
                let (result, allocations) =
                    crate::with_binary_window_normalization_allocation_failure(|| {
                        term.with_binary_bytes(|bytes| {
                            assert_eq!(Some(bytes), expected.as_deref());
                            if bytes.len() > 64 {
                                assert_eq!(
                                    bytes.as_ptr(),
                                    retained.as_ref().unwrap().as_bytes().as_ptr()
                                );
                            }
                        })
                    });
                assert_eq!(result.unwrap(), expected.as_ref().map(|_| ()));
                assert_eq!(allocations, 0);
                if let Some(bytes) = expected {
                    for (start, len) in [(0, bytes.len()), (bytes.len(), 0), (0, 0)] {
                        assert_eq!(
                            term.with_binary_window(start, len, |part| part.to_vec())
                                .unwrap(),
                            Some(bytes[start..start + len].to_vec())
                        );
                    }
                    for (start, len) in [(bytes.len(), 1), (usize::MAX, 1)] {
                        assert_eq!(
                            term.with_binary_window(start, len, |_| panic!(
                                "out-of-range callback"
                            ))
                            .unwrap(),
                            None
                        );
                    }
                }
            })
            .unwrap();
        assert_eq!(
            owner
                .with_owner_term_ref(*root, |term| term.copy_aligned_bitstring_bytes())
                .unwrap()
                .unwrap(),
            *expected,
            "{literal:?}",
        );
    }
    owner.close();
}

#[test]
fn exact_bitstring_payload_rejects_extent_and_nonzero_trailing_bits() {
    for (bytes, bit_len, expected) in [
        (
            vec![0x80],
            0,
            OwnedBitstringBytesRejection::ByteExtentMismatch {
                expected: 0,
                observed: 1,
            },
        ),
        (
            vec![0x80],
            9,
            OwnedBitstringBytesRejection::ByteExtentMismatch {
                expected: 2,
                observed: 1,
            },
        ),
        (
            vec![0x81],
            1,
            OwnedBitstringBytesRejection::NonZeroTrailingBits { unused_bits: 7 },
        ),
        (
            vec![0xff],
            7,
            OwnedBitstringBytesRejection::NonZeroTrailingBits { unused_bits: 1 },
        ),
        (
            vec![0xa5, 0x81],
            9,
            OwnedBitstringBytesRejection::NonZeroTrailingBits { unused_bits: 7 },
        ),
    ] {
        let observed = match OwnedBitstringBytes::try_from_vec(bytes, bit_len) {
            Ok(_) => panic!("a malformed bit payload must reject"),
            Err(rejection) => rejection,
        };
        assert_eq!(observed, expected);
    }
    for (bytes, bit_len) in [
        (Vec::new(), 0),
        (vec![0x80], 1),
        (vec![0xfe], 7),
        (vec![0xa5], 8),
        (vec![0xa5, 0x80], 9),
    ] {
        assert!(OwnedBitstringBytes::try_from_vec(bytes, bit_len).is_ok());
    }
}

#[test]
fn direct_term_builder_preserves_exact_bit_extent_and_storage_threshold() {
    let mut partial_511 = vec![0x5a; 64];
    *partial_511.last_mut().unwrap() &= 0xfe;
    let cases = [
        (vec![0x80], 1, ObjectKind::BitBinary, false),
        (vec![0xfe], 7, ObjectKind::BitBinary, false),
        (vec![0xa5], 8, ObjectKind::Binary, false),
        (vec![0xa5, 0x80], 9, ObjectKind::BitBinary, false),
        (partial_511, 511, ObjectKind::BitBinary, false),
        (vec![0x5a; 64], 512, ObjectKind::Binary, false),
        (
            {
                let mut bytes = vec![0x5a; 65];
                *bytes.last_mut().unwrap() = 0x80;
                bytes
            },
            513,
            ObjectKind::BitBinary,
            true,
        ),
    ];
    for (bytes, bit_len, expected_kind, expected_leased) in cases {
        let domain = Domain::new();
        let mut owner = RegionSetOwner::build(&domain.lease, FreshB5Input::empty()).unwrap();
        let expected = bytes.clone();
        let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
            assert!(roots.is_empty());
            let payload = OwnedBitstringBytes::try_from_vec(bytes, bit_len).unwrap();
            let bitstring = builder.bitstring(payload)?;
            builder.select_result(bitstring)
        })
        .unwrap()
        .prepare_same_vm_process_term_build(
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
        )
        .unwrap();
        let commit = owner
            .install_prepared_term_build(
                &domain.lease,
                Box::new([]),
                RegionSetFragmentInstallVHeapBase {
                    young_binary_words: 11,
                    old_binary_words: 17,
                },
                plan,
            )
            .unwrap();
        assert_eq!(
            built_bitstring_snapshot(&owner, commit.exported_root),
            (expected_kind, bit_len, expected.clone(), expected_leased)
        );
        assert_eq!(
            commit.replacement_young_binary_words,
            11 + if expected_leased {
                expected.len() / BEAM_WORD_BYTES
            } else {
                0
            }
        );
        assert_eq!(commit.replacement_old_binary_words, 17);
        owner.close();
    }
}

#[test]
fn direct_bitstring_owner_preparation_and_install_failure_preserve_authority() {
    let domain = Domain::new();
    let owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let young = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let old = owner
        .direct_execution_word_for_test(DirectSpace::Old, 0, DirectKind::Cons)
        .unwrap();
    let before = owner_projection_state(&owner);
    let leased_payload = || {
        let mut bytes = vec![0x5a; 65];
        *bytes.last_mut().unwrap() = 0x80;
        OwnedBitstringBytes::try_from_vec(bytes, 513).unwrap()
    };

    arm_prepared_owner_allocation_fault();
    let rejected = PreparedTermBuildPlan::build(0, |builder, _roots| {
        let bitstring = builder.bitstring(leased_payload())?;
        builder.select_result(bitstring)
    });
    assert!(matches!(
        rejected,
        Err(RegionSetTermBuildRejection::Allocation)
    ));
    assert_eq!(owner_projection_state(&owner), before);
    let identity = owner.root_scan_identity(&domain.lease).unwrap();
    for root in [young, old] {
        owner.shallow_validate_root_word(&identity, root).unwrap();
    }

    let plan = PreparedTermBuildPlan::build(0, |builder, _roots| {
        let bitstring = builder.bitstring(leased_payload())?;
        builder.select_result(bitstring)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let mut empty_owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let empty_before = owner_projection_state(&empty_owner);
    arm_exact_box_overcapacity_fault();
    let rejected = empty_owner.install_prepared_term_build(
        &domain.lease,
        Box::new([]),
        RegionSetFragmentInstallVHeapBase {
            young_binary_words: 23,
            old_binary_words: 29,
        },
        plan,
    );
    assert_eq!(
        rejected.unwrap_err(),
        RegionSetTermBuildRejection::Allocation
    );
    assert_eq!(owner_projection_state(&empty_owner), empty_before);
    empty_owner.close();
    assert_eq!(owner_projection_state(&owner), before);
    let identity = owner.root_scan_identity(&domain.lease).unwrap();
    for root in [young, old] {
        owner.shallow_validate_root_word(&identity, root).unwrap();
    }
    owner.close();
}

#[test]
fn direct_term_builder_selects_exact_inline_and_leased_binary_storage() {
    for (bytes, expected_leased) in [
        (Vec::new(), false),
        (vec![0xa5], false),
        ((0_u8..60).collect::<Vec<_>>(), false),
        ((0_u8..65).collect::<Vec<_>>(), true),
    ] {
        let domain = Domain::new();
        let mut owner = RegionSetOwner::build(&domain.lease, FreshB5Input::empty()).unwrap();
        let expected = bytes.clone();
        let expected_imported_words = if expected_leased {
            bytes.len() / BEAM_WORD_BYTES
        } else {
            0
        };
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
        let commit = owner
            .install_prepared_term_build(
                &domain.lease,
                Box::new([]),
                RegionSetFragmentInstallVHeapBase {
                    young_binary_words: 11,
                    old_binary_words: 17,
                },
                plan,
            )
            .unwrap();
        assert_eq!(
            built_binary_snapshot(&owner, commit.exported_root),
            (expected, expected_leased)
        );
        assert_eq!(
            commit.replacement_young_binary_words,
            11 + expected_imported_words
        );
        assert_eq!(commit.replacement_old_binary_words, 17);
        owner.close();
    }
}

#[test]
fn fitting_binary_context_build_preserves_roots_reserve_and_refusal() {
    let domain = Domain::new();
    let bytes = (0_u8..160).collect::<Vec<_>>();
    let input = FreshB5Input {
        young: FreshDirectInput {
            words: leased_binary_words(
                ObjectKind::Binary,
                0,
                1_280,
                1,
                DescriptorSlotGeneration::INITIAL,
            )
            .into_boxed_slice(),
            starts: Box::new([
                DirectStartShape::Boxed,
                DirectStartShape::Interior,
                DirectStartShape::Interior,
                DirectStartShape::Interior,
                DirectStartShape::Interior,
                DirectStartShape::Interior,
            ]),
            capacity: 64,
        },
        old: direct_input_with_capacity(2, 8, DirectStartShape::Boxed),
        resident_descriptors: Box::new([Some(binary_storage_lease(
            BinaryLeaseGeneration::Young,
            BinaryStorage::ordinary(bytes.clone().into()),
        ))]),
        descriptor_capacity: 8,
    };
    let mut owner = RegionSetOwner::build(&domain.lease, input).unwrap();
    let binary = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let tuple = owner
        .direct_execution_word_for_test(DirectSpace::Old, 0, DirectKind::Boxed)
        .unwrap();
    // Grow the actual direct buffers and typed cold vector so the following
    // imports and term build append into reserved storage.
    let grown = owner
        .grow_stopped_inner(
            Some(&domain.lease),
            Box::new([binary, tuple]),
            B5Growth {
                young_capacity: 128,
                old_capacity: 8,
                cold_capacity: 16,
            },
            RelocationFaultSelector::default(),
        )
        .unwrap_or_else(|failure| panic!("resident fixture growth: {:?}", failure.rejection));
    owner = grown.owner;
    let binary = grown.roots[0];
    let tuple = grown.roots[1];
    let resident_bytes = owner.requested_bytes().unwrap();
    assert_eq!(super::b5_families::remaining_cold_slots(&owner), 15);
    let base = RegionSetFragmentInstallVHeapBase {
        young_binary_words: bytes.len() / BEAM_WORD_BYTES,
        old_binary_words: 0,
    };
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let (resource, _close_calls, _drops) = resource_fixture(None);
    let first = fragments.sealed_resource(resource.clone(), 1);
    let transit = owner
        .prepare_fragment_heap_copy_transit(&domain.lease, first)
        .unwrap();
    let before_import_reserve = super::b5_families::remaining_cold_slots(&owner);
    let single = owner
        .install_fragment_copy_inner(
            &domain.lease,
            Box::new([binary, tuple]),
            transit,
            base,
            Some(1),
            None,
            None,
            FragmentHeapCopyFaultSelector::default(),
        )
        .unwrap_or_else(|failure| panic!("single resident import: {:?}", failure.rejection));
    owner = single.owner;
    assert_eq!(
        owner.requested_bytes().unwrap(),
        resident_bytes + size_of::<ContainedResourceDescriptor>()
    );
    let after_single_reserve = super::b5_families::remaining_cold_slots(&owner);
    assert_eq!(before_import_reserve - after_single_reserve, 1);
    assert_eq!(
        single.replacement_young_binary_words,
        base.young_binary_words
    );
    let mut roots = single.existing_roots.into_vec();
    roots.extend(single.exported_roots);
    let mut transits = Vec::new();
    for _ in 0..2 {
        let fragment = fragments.sealed_resource(resource.clone(), 1);
        transits.push(
            owner
                .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
                .unwrap(),
        );
    }
    drop(resource);
    let batch = owner
        .install_multi_fragment_copy_with_output(
            &domain.lease,
            roots.into_boxed_slice(),
            transits,
            MultiFragmentOutputPlan::ExportSelectedRoots {
                expected: 2,
                incoming_message_copy: None,
            },
            base,
            &OwnedTermImportBatchFaultSelector::default(),
        )
        .unwrap_or_else(|failure| panic!("batch resident import: {:?}", failure.rejection));
    owner = batch.owner;
    assert_eq!(
        owner.requested_bytes().unwrap(),
        resident_bytes + 3 * size_of::<ContainedResourceDescriptor>()
    );
    assert_eq!(
        after_single_reserve - super::b5_families::remaining_cold_slots(&owner),
        2
    );
    assert_eq!(
        batch.replacement_young_binary_words,
        base.young_binary_words
    );
    let mut roots = batch.existing_roots.into_vec();
    roots.extend(batch.exported_roots);
    let roots = roots.into_boxed_slice();
    // A fitting float retains the reserved cold seats and roots.
    let float = PreparedTermBuildPlan::build(0, |builder, _roots| {
        let result = builder.float(1.25)?;
        builder.select_result(result)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(roots.len(), Box::new([])).unwrap(),
    )
    .unwrap();
    let original_roots = roots.clone();
    let before_float = owner_projection_state(&owner);
    let commit = owner
        .install_prepared_term_build(&domain.lease, roots, base, float)
        .unwrap();
    assert!(commit.rewritten_existing_roots.is_none());
    assert_eq!(
        owner_projection_state(&owner).base_address,
        before_float.base_address
    );
    let roots = original_roots;
    let before = owner_projection_state(&owner);
    let before_base = super::b5_families::physical_identity(&owner);
    let before_bytes = owner.requested_bytes().unwrap();
    let source = owner
        .with_owner_term_ref(roots[0], |term| {
            term.prepare_binary_match_source().unwrap().unwrap()
        })
        .unwrap();
    let PreparedResidentBinaryMatchBacking::Leased { descriptor, .. } = &source.backing else {
        panic!("the fixture keeps the original binary backing");
    };
    let backing = descriptor.owner().storage().refc_info().id;
    // Local fun values carry OTP's normalized creator identity, as in
    // the existing same-VM local-fun build fixtures.
    let creator = domain.vm.mint_pid(0, 0).unwrap();
    let local_pid = domain.vm.mint_pid(101, 3).unwrap();
    let local_ref = domain.vm.mint_ref_words(&[173, 0, 7]).unwrap();
    let node = Atom::known("append-qualified@identity.test");
    let external_pid = Pid::external(erly_symbols::Pid::new(node.clone(), 7, 3, 41));
    let external_ref = Ref::external(erly_symbols::Ref::new(node.clone(), 41, &[5, 6, 7]).unwrap());
    struct AppendPayload(Arc<AtomicUsize>);
    impl Drop for AppendPayload {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }
    let payload_drops = Arc::new(AtomicUsize::new(0));
    let program = Arc::new(AppendPayload(Arc::clone(&payload_drops)));
    let payload_probe = Arc::downgrade(&program);
    let magic_payload = MagicPayload::new(program);
    let magic_identity = domain.vm.mint_ref_words(&[179, 0, 7]).unwrap();
    let make_plan = || {
        PreparedTermBuildPlan::build(0, |builder, _roots| {
            let context = builder.binary_match_context(&source)?;
            let fun = builder.loaded_local_fun(
                Atom::known("append_fixture"),
                Atom::known("captured"),
                creator.clone(),
                1,
                7,
                5,
                5,
                91,
                None,
                &[context],
            )?;
            let pid = builder.pid(local_pid.clone())?;
            let reference = builder.reference(local_ref.clone())?;
            let external_pid = builder.pid(external_pid.clone())?;
            let external_ref = builder.reference(external_ref.clone())?;
            let magic = builder.magic_reference(magic_identity.clone(), magic_payload.clone())?;
            let shared_tail = builder.cons(fun, magic)?;
            let shared_list = builder.cons(context, shared_tail)?;
            let result = builder.tuple(&[
                context,
                fun,
                pid,
                reference,
                external_pid,
                external_ref,
                magic,
                shared_list,
            ])?;
            builder.select_result(result)
        })
        .unwrap()
        .prepare_same_vm_process_term_build(
            |atom| -> Result<AtomIndex, core::convert::Infallible> {
                Ok(atom_registry::intern_atom(&atom))
            },
            TermBuildRootMap::from_complete_inventory_ordinals(roots.len(), Box::new([])).unwrap(),
        )
        .unwrap()
    };
    let foreign = Domain::new();
    let foreign_plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let result = builder.pid(foreign.vm.mint_pid(101, 3).unwrap())?;
        builder.select_result(result)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(roots.len(), Box::new([])).unwrap(),
    )
    .unwrap();
    let refusal = owner
        .install_prepared_term_build(&domain.lease, roots.clone(), base, foreign_plan)
        .unwrap_err();
    assert_eq!(refusal, RegionSetTermBuildRejection::PidIdentity);
    assert_eq!(owner_projection_state(&owner), before);
    domain.vm.fail_next_node_identity_admission();
    let refusal = owner
        .install_prepared_term_build(&domain.lease, roots.clone(), base, make_plan())
        .unwrap_err();
    assert_eq!(refusal, RegionSetTermBuildRejection::Allocation);
    assert_eq!(owner_projection_state(&owner), before);
    assert_eq!(domain.vm.retained_node_identity_count(&node), 0);
    let mut refused = make_plan();
    prepared_graph_mut(&mut refused).root = usize::MAX;
    match owner.try_install_prepared_term_tail(
        &domain.lease,
        &roots,
        prepared_graph_mut(&mut refused),
        base,
    ) {
        Err(error) => assert_eq!(error, RegionSetTermBuildRejection::InvalidBuiltTerm),
        Ok(_) => panic!("the malformed result ordinal must refuse before publication"),
    }
    assert_eq!(owner_projection_state(&owner), before);
    let borrowed_magic = prepared_graph(&refused)
        .nodes
        .iter()
        .find_map(|node| match node {
            TermBuildNode::MagicRef { descriptor } => descriptor.as_ref(),
            _ => None,
        })
        .expect("the refused plan still owns its unconsumed magic descriptor");
    assert!(
        borrowed_magic
            .get()
            .payload
            .downcast_ref::<AppendPayload>()
            .is_some()
    );
    assert_eq!(payload_drops.load(Ordering::Relaxed), 0);
    drop(refused);
    assert_eq!(domain.vm.retained_node_identity_count(&node), 0);
    let appended = owner
        .install_prepared_term_build(&domain.lease, roots.clone(), base, make_plan())
        .unwrap();
    assert!(appended.rewritten_existing_roots.is_none());
    assert_eq!(super::b5_families::physical_identity(&owner), before_base);
    assert_eq!(
        owner.requested_bytes().unwrap(),
        before_bytes
            + size_of::<ResidentFunDescriptor>()
            + size_of::<ContainedMagicRefDescriptor>()
            + size_of::<ResidentRefDescriptor>()
    );
    assert_eq!(
        owner.requested_bytes().unwrap(),
        super::b5_families::physical_requested_bytes(&owner)
    );
    assert!(owner.requested_bytes().unwrap() >= resident_bytes);
    assert_eq!(
        appended.replacement_young_binary_words,
        base.young_binary_words * 2
    );
    for root in roots {
        owner.with_owner_term_ref(root, |_| ()).unwrap();
    }
    let result = owner
        .with_owner_term_ref(appended.exported_root, |term| {
            assert_eq!(term.tuple_arity().unwrap(), Some(8));
            term.with_tuple_element(1, |fun| {
                let metadata = fun.fun_metadata().unwrap().unwrap();
                assert_eq!(metadata.creator, Some(creator));
                assert_eq!(metadata.environment_len, 1);
                assert_eq!(metadata.fun_label, 7);
            })
            .unwrap()
            .unwrap();
            for (index, expected) in [(2, &local_pid), (4, &external_pid)] {
                term.with_tuple_element(index, |pid| {
                    pid.with_pid(|identity| assert_eq!(identity, expected))
                        .unwrap()
                        .unwrap();
                })
                .unwrap()
                .unwrap();
            }
            for (index, expected) in [(3, &local_ref), (5, &external_ref)] {
                term.with_tuple_element(index, |reference| {
                    reference
                        .with_ordinary_ref(|identity| assert_eq!(identity, expected))
                        .unwrap()
                        .unwrap();
                })
                .unwrap()
                .unwrap();
            }
            term.with_tuple_element(6, |magic| {
                magic
                    .with_magic_ref(|identity, payload| {
                        assert_eq!(identity, &magic_identity);
                        assert!(payload.downcast_ref::<AppendPayload>().is_some());
                    })
                    .unwrap()
                    .unwrap();
            })
            .unwrap()
            .unwrap();
            term.with_tuple_element(7, |list| {
                list.with_cons(|head, tail| {
                    assert_eq!(head.copy_aligned_bitstring_bytes().unwrap().unwrap(), bytes);
                    tail.with_cons(|fun, magic| {
                        assert_eq!(fun.fun_metadata().unwrap().unwrap().environment_len, 1);
                        magic
                            .with_magic_ref(|identity, payload| {
                                assert_eq!(identity, &magic_identity);
                                assert!(payload.downcast_ref::<AppendPayload>().is_some());
                            })
                            .unwrap()
                            .unwrap();
                    })
                    .unwrap()
                    .unwrap();
                })
                .unwrap()
                .unwrap();
            })
            .unwrap()
            .unwrap();
            term.with_tuple_element(0, |context| {
                assert_eq!(
                    context.copy_aligned_bitstring_bytes().unwrap().unwrap(),
                    bytes
                );
                context.prepare_binary_match_source().unwrap().unwrap()
            })
            .unwrap()
            .unwrap()
        })
        .unwrap();
    let PreparedResidentBinaryMatchBacking::Leased { descriptor, .. } = &result.backing else {
        panic!("the match context retains the same complete binary owner");
    };
    assert_eq!(descriptor.owner().storage().refc_info().id, backing);
    assert_eq!(descriptor.owner().retained_byte_charge(), bytes.len());
    assert_eq!(domain.vm.retained_node_identity_count(&node), 2);
    drop(magic_payload);
    assert!(payload_probe.upgrade().is_some());
    assert_eq!(payload_drops.load(Ordering::Relaxed), 0);
    owner.close();
    assert!(payload_probe.upgrade().is_none());
    assert_eq!(payload_drops.load(Ordering::Relaxed), 1);
    assert_eq!(domain.vm.retained_node_identity_count(&node), 0);
}

#[test]
fn binary_match_slice_pins_active_backing_without_losing_writer_charge() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let bytes = (0_u8..160).collect::<Vec<_>>();
    let placeholder = OwnedBitstringBytes::try_from_vec(bytes.clone(), 1_280).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _roots| {
        let binary = builder
            .active_writable_from_placeholder(&placeholder, RegionSetWritableAppendMode::Private)?;
        builder.select_result(binary)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let original = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap();
    let source = owner
        .with_owner_term_ref(original.exported_root, |term| {
            term.prepare_binary_match_source().unwrap().unwrap()
        })
        .unwrap();
    let PreparedResidentBinaryMatchBacking::Leased { descriptor, .. } = &source.backing else {
        panic!("the accumulator retains its backing allocation");
    };
    let descriptor = match descriptor {
        BinaryMatchLease::Owned(lease) => ResidentBinaryLeaseRef::Writable(lease),
        BinaryMatchLease::Borrowed(lease) => *lease,
    };
    descriptor.validate().unwrap();
    assert_eq!(descriptor.owner().retained_byte_charge(), bytes.len());
    let backing_id = descriptor.owner().storage().refc_info().id;
    assert!(original.replacement_young_binary_words > bytes.len() / BEAM_WORD_BYTES);
    let plan = PreparedTermBuildPlan::build(1, |builder, _roots| {
        let slice = builder.binary_match_value(
            &source,
            &PreparedResidentBinaryMatchValue::Binary {
                bit_start: 128,
                bit_len: 640,
            },
        )?;
        builder.select_result(slice)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([0])).unwrap(),
    )
    .unwrap();
    let slice = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([original.exported_root]),
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: original.replacement_young_binary_words,
                old_binary_words: original.replacement_old_binary_words,
            },
            plan,
        )
        .unwrap();
    assert_eq!(
        owner
            .with_owner_term_ref(slice.exported_root, |term| {
                term.copy_aligned_bitstring_bytes().unwrap().unwrap()
            })
            .unwrap(),
        bytes[16..96],
    );
    let sliced_source = owner
        .with_owner_term_ref(slice.exported_root, |term| {
            term.prepare_binary_match_source().unwrap().unwrap()
        })
        .unwrap();
    let PreparedResidentBinaryMatchBacking::Leased {
        descriptor,
        bit_start,
    } = &sliced_source.backing
    else {
        panic!("the slice retains the original backing");
    };
    let descriptor = match descriptor {
        BinaryMatchLease::Owned(lease) => ResidentBinaryLeaseRef::Writable(lease),
        BinaryMatchLease::Borrowed(lease) => *lease,
    };
    descriptor.validate().unwrap();
    assert!(!descriptor.writable_active());
    assert_eq!(*bit_start, 128);
    assert_eq!(descriptor.owner().storage().refc_info().id, backing_id);
    assert_eq!(descriptor.owner().retained_byte_charge(), bytes.len());
    assert_eq!(
        slice.replacement_young_binary_words,
        original.replacement_young_binary_words + bytes.len() / BEAM_WORD_BYTES,
    );
    // A large byte-sized tail beginning between bytes must retain its
    // window rather than repack, and must not advance the live cursor.
    let mut context_source = sliced_source;
    context_source.bit_position = 3;
    context_source.bit_end = 635;
    let prepare = |plan: PreparedTermBuildPlan| {
        plan.prepare_same_vm_process_term_build(
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([0])).unwrap(),
        )
        .unwrap()
    };
    let context_plan = prepare(
        PreparedTermBuildPlan::build(1, |builder, _| {
            let context = builder.binary_match_context(&context_source)?;
            builder.select_result(context)
        })
        .unwrap(),
    );
    let context = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([slice.exported_root]),
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: slice.replacement_young_binary_words,
                old_binary_words: slice.replacement_old_binary_words,
            },
            context_plan,
        )
        .unwrap();
    let tail_source = owner
        .with_owner_term_ref(context.exported_root, |term| {
            term.prepare_binary_match_source().unwrap().unwrap()
        })
        .unwrap();
    let tail_plan = prepare(
        PreparedTermBuildPlan::build(1, |builder, _| {
            let tail = builder.binary_match_tail(&tail_source)?;
            builder.select_result(tail)
        })
        .unwrap(),
    );
    let tail = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([context.exported_root]),
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: context.replacement_young_binary_words,
                old_binary_words: context.replacement_old_binary_words,
            },
            tail_plan,
        )
        .unwrap();
    let saved_context = tail
        .rewritten_existing_roots
        .as_ref()
        .map_or(context.exported_root, |roots| roots[0]);
    owner
        .with_owner_term_ref(saved_context, |term| {
            let unchanged = term.prepare_binary_match_source().unwrap().unwrap();
            assert_eq!(unchanged.bit_position(), 3);
            assert_eq!(unchanged.bit_end(), 635);
        })
        .unwrap();
    owner
        .with_owner_term_ref(tail.exported_root, |term| {
            assert_eq!(term.bitstring_bit_len().unwrap(), Some(632));
            let expected = bytes[16..96]
                .windows(2)
                .map(|pair| (pair[0] << 3) | (pair[1] >> 5))
                .collect::<Vec<_>>();
            assert_eq!(term.as_binary_bytes().unwrap().unwrap(), expected);
            let normalized = term.prepare_binary_match_source().unwrap().unwrap();
            let PreparedResidentBinaryMatchBacking::Leased {
                descriptor,
                bit_start,
            } = &normalized.backing
            else {
                panic!("large unaligned tail retains the source backing");
            };
            assert_eq!(*bit_start, 131);
            assert_eq!(descriptor.owner().storage().refc_info().id, backing_id);
            assert_eq!(descriptor.owner().retained_byte_charge(), bytes.len());
        })
        .unwrap();
    assert_eq!(
        tail.replacement_young_binary_words,
        context.replacement_young_binary_words + bytes.len() / BEAM_WORD_BYTES
    );
    // OTP erl_bits.c retains large sub-bitstrings at the original offset
    // even when their visible bit count is byte-sized. The Rust retained-
    // range normalization API remains a separate projection.
    let extraction_plan = prepare(
        PreparedTermBuildPlan::build(1, |builder, roots| {
            let value = builder.binary_match_value_from_root(
                roots.get(0).unwrap(),
                &tail_source,
                &PreparedResidentBinaryMatchValue::Binary {
                    bit_start: 3,
                    bit_len: 632,
                },
            )?;
            builder.select_result(value)
        })
        .unwrap(),
    );
    let extraction = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([saved_context]),
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: tail.replacement_young_binary_words,
                old_binary_words: tail.replacement_old_binary_words,
            },
            extraction_plan,
        )
        .unwrap();
    owner
        .with_owner_term_ref(extraction.exported_root, |term| {
            let source = term.prepare_binary_match_source().unwrap().unwrap();
            let PreparedResidentBinaryMatchBacking::Leased {
                descriptor,
                bit_start,
            } = &source.backing
            else {
                panic!("large match keeps its original lease");
            };
            assert_eq!(*bit_start, 131);
            assert_eq!(source.bit_len, 632);
            assert_eq!(descriptor.owner().storage().refc_info().id, backing_id);
            assert_eq!(descriptor.owner().retained_byte_charge(), bytes.len());
        })
        .unwrap();
    let detached = owner
        .detach_fragment_root_batch_for_test(&domain.lease, &[extraction.exported_root])
        .result
        .unwrap();
    assert_eq!(detached.report.manifest_leases, 1);
    owner.close();
}

#[test]
fn active_writable_build_publishes_one_epoch_qualified_empty_lease() {
    for fitting in [false, true] {
        let domain = Domain::new();
        let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        if fitting {
            // Reserve real resident tail capacity through the existing stopped
            // growth transaction, without inventing a descriptor or root.
            let grown = owner
                .grow_stopped_inner(
                    Some(&domain.lease),
                    Box::new([]),
                    B5Growth {
                        young_capacity: 64,
                        old_capacity: 0,
                        cold_capacity: 4,
                    },
                    RelocationFaultSelector::default(),
                )
                .unwrap_or_else(|failure| panic!("writer tail reserve: {:?}", failure.rejection));
            owner = grown.owner;
        }
        let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
            assert!(roots.is_empty());
            let writable = builder.active_writable_binary(257)?;
            builder.select_result(writable)
        })
        .unwrap()
        .prepare_same_vm_process_term_build(
            |_atom| -> Result<AtomIndex, core::convert::Infallible> {
                unreachable!("the writable plan contains no atoms")
            },
            TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
        )
        .unwrap();
        let before = owner_projection_state(&owner);
        let before_identity = owner.owner_identity().unwrap();
        let expected_backing = match &prepared_graph(&plan).nodes[0] {
            TermBuildNode::Binary {
                payload: Some(TermBuildBinaryPayload::Leased(lease)),
                ..
            } => lease.owner.root_identity(),
            _ => panic!("the prepared writer retains its exact carrier"),
        };
        let commit = if fitting {
            // Overflow rejects after staging but before publication, returning
            // the same prepared owner and writer epoch for a genuine retry.
            let (plan, rejection) = match owner.try_install_prepared_term_tail_build(
                &domain.lease,
                &[],
                plan,
                RegionSetFragmentInstallVHeapBase {
                    young_binary_words: usize::MAX,
                    old_binary_words: 0,
                },
            ) {
                Err(failure) => failure,
                Ok(_) => panic!("the fresh carrier charge must overflow before publication"),
            };
            assert_eq!(rejection, RegionSetTermBuildRejection::Capacity);
            assert_eq!(owner_projection_state(&owner), before);
            match &prepared_graph(&plan).nodes[0] {
                TermBuildNode::Binary {
                    payload: Some(TermBuildBinaryPayload::Leased(lease)),
                    ..
                } => {
                    assert_eq!(lease.owner.root_identity(), expected_backing);
                    assert_eq!(lease.writable_epoch, 1);
                    assert!(lease.writable_active);
                }
                _ => panic!("refusal preserves the prepared carrier"),
            }
            match owner.try_install_prepared_term_tail_build(
                &domain.lease,
                &[],
                plan,
                RegionSetFragmentInstallVHeapBase::default(),
            ) {
                Ok(Ok(commit)) => commit,
                Ok(Err(_plan)) => panic!("the reserved writer must fit"),
                Err((_plan, rejection)) => panic!("fitting writer: {rejection:?}"),
            }
        } else {
            let plan = match owner.try_install_prepared_term_tail_build(
                &domain.lease,
                &[],
                plan,
                RegionSetFragmentInstallVHeapBase::default(),
            ) {
                Ok(Err(plan)) => plan,
                Ok(Ok(_)) => panic!("a header-only owner has no writer tail capacity"),
                Err((_plan, rejection)) => {
                    panic!("writer capacity refusal: {rejection:?}")
                }
            };
            assert_eq!(owner_projection_state(&owner), before);
            match &prepared_graph(&plan).nodes[0] {
                TermBuildNode::Binary {
                    payload: Some(TermBuildBinaryPayload::Leased(lease)),
                    ..
                } => {
                    assert_eq!(lease.owner.root_identity(), expected_backing);
                    assert_eq!(lease.writable_epoch, 1);
                }
                _ => panic!("capacity refusal preserves the prepared carrier"),
            }
            owner
                .install_prepared_term_build(
                    &domain.lease,
                    Box::new([]),
                    RegionSetFragmentInstallVHeapBase::default(),
                    plan,
                )
                .unwrap()
        };
        assert_eq!(commit.replacement_young_binary_words, 257 / BEAM_WORD_BYTES);
        assert_eq!(commit.replacement_old_binary_words, 0);
        if fitting {
            assert!(commit.rewritten_existing_roots.is_none());
            assert_eq!(owner.owner_identity().unwrap(), before_identity);
        }
        let source = LiveB5Source::open(&owner).unwrap();
        let DecodedExecutionWord::Direct(reference) = commit.exported_root.decode().unwrap() else {
            panic!("an active writable root must be one direct binary window")
        };
        let (space, index, kind) = source
            .direct_coordinate(reference, RelocationWordLocation::Root(0))
            .unwrap();
        assert_eq!(kind, DirectKind::Boxed);
        let header = match source.word(space, index).unwrap().decode_control().unwrap() {
            ObjectStorageControl::Header(header) => header,
            _ => panic!("an active writable root starts with its object header"),
        };
        let window = source.validate_binary_window(space, index, header).unwrap();
        assert_eq!(window.bit_len, 0);
        assert_eq!(window.bit_start, Some(0));
        assert_eq!(window.active_writable_epoch, Some(1));
        let lease = window.lease.expect("the empty active value stays leased");
        let (_, plan, record) = source.record_pointer(lease.slot_index).unwrap();
        assert_eq!(plan.kind, DescriptorRecordKind::ResidentBinaryLease);
        let descriptor = record.binary_lease();
        assert_eq!(descriptor.writable_epoch(), 1);
        assert!(descriptor.writable_active());
        assert!(descriptor.owner().is_active_writable_storage());
        assert_eq!(descriptor.owner().accessible_bytes(), &[] as &[u8]);
        assert_eq!(descriptor.owner().retained_byte_charge(), 257);
        owner
            .with_owner_term_ref(commit.exported_root, |binary| {
                assert_eq!(binary.bitstring_referenced_byte_size().unwrap(), Some(257));
            })
            .unwrap();

        let assert_original_is_current = |owner: &RegionSetOwner| {
            let source = LiveB5Source::open(owner).unwrap();
            let DecodedExecutionWord::Direct(reference) = commit.exported_root.decode().unwrap()
            else {
                panic!("the retained active root must remain direct")
            };
            let (space, index, _) = source
                .direct_coordinate(reference, RelocationWordLocation::Root(0))
                .unwrap();
            let header = match source.word(space, index).unwrap().decode_control().unwrap() {
                ObjectStorageControl::Header(header) => header,
                _ => panic!("the retained active root must remain initialized"),
            };
            let window = source.validate_binary_window(space, index, header).unwrap();
            assert_eq!(window.active_writable_epoch, Some(1));
            assert_eq!(window.bit_len, 0);
            let lease = window.lease.unwrap();
            let (_, _, record) = source.record_pointer(lease.slot_index).unwrap();
            let descriptor = record.binary_lease();
            assert_eq!(descriptor.writable_epoch(), 1);
            assert!(descriptor.writable_active());
            assert_eq!(descriptor.owner().accessible_bytes(), &[] as &[u8]);
            assert_eq!(descriptor.owner().retained_byte_charge(), 257);
        };

        arm_active_writable_allocation_fault();
        let allocation_rejection = match PreparedTermBuildPlan::build(0, |builder, _roots| {
            let writable = builder.active_writable_binary(64)?;
            builder.select_result(writable)
        }) {
            Ok(_) => panic!("the injected active-owner allocation fault must reject"),
            Err(rejection) => rejection,
        };
        assert_eq!(
            allocation_rejection,
            RegionSetTermBuildRejection::Allocation
        );
        assert_original_is_current(&owner);

        arm_exact_box_overcapacity_fault();
        let seal_rejection = match PreparedTermBuildPlan::build(0, |builder, _roots| {
            let writable = builder.active_writable_binary(64)?;
            builder.select_result(writable)
        }) {
            Ok(_) => panic!("the injected active plan seal fault must reject"),
            Err(rejection) => rejection,
        };
        assert_eq!(seal_rejection, RegionSetTermBuildRejection::Allocation);
        assert_original_is_current(&owner);
        owner.close();
    }
}

#[test]
fn fresh_writable_finalization_is_exact_and_forces_the_next_append_to_copy() {
    let domain = Domain::new();
    for (bytes, bits, expected_charge) in
        [(Vec::new(), 0, 0), (vec![0x80], 1, 1), (vec![0xa5], 8, 1)]
    {
        for fitting in [false, true] {
            let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
            let retained = if fitting {
                let grown = owner
                    .grow_stopped_inner(
                        Some(&domain.lease),
                        Box::new([]),
                        B5Growth {
                            young_capacity: 64,
                            old_capacity: 0,
                            cold_capacity: 4,
                        },
                        RelocationFaultSelector::default(),
                    )
                    .unwrap_or_else(|failure| {
                        panic!("fresh writer tail reserve: {:?}", failure.rejection)
                    });
                owner = grown.owner;
                let plan = PreparedTermBuildPlan::build(0, |builder, _| {
                    let value = builder.small(37)?;
                    let root = builder.tuple(&[value])?;
                    builder.select_result(root)
                })
                .unwrap()
                .prepare_same_vm_process_term_build(
                    |_atom| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                    TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                )
                .unwrap();
                Some(
                    owner
                        .install_prepared_term_build(
                            &domain.lease,
                            Box::new([]),
                            RegionSetFragmentInstallVHeapBase::default(),
                            plan,
                        )
                        .unwrap()
                        .exported_root,
                )
            } else {
                None
            };
            let semantic_before = owner.heap_word_observation();
            let writer = if fitting {
                let payload = OwnedBitstringBytes::try_from_vec(bytes.clone(), bits).unwrap();
                let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
                    assert!(roots.is_empty());
                    let writer = builder.fresh_writable_from_placeholder(&payload)?;
                    builder.select_result(writer)
                })
                .unwrap()
                .prepare_same_vm_process_term_build(
                    |_atom| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                    TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                )
                .unwrap();
                let before = owner.owner_identity().unwrap();
                let commit = match owner.try_install_prepared_term_tail_build(
                    &domain.lease,
                    &[],
                    plan,
                    RegionSetFragmentInstallVHeapBase::default(),
                ) {
                    Ok(Ok(commit)) => commit,
                    Ok(Err(_)) => {
                        panic!("the full-extent fresh seed must fit its admitted tail")
                    }
                    Err((_, rejection)) => panic!("fresh seed tail rejected: {rejection:?}"),
                };
                assert!(commit.rewritten_existing_roots.is_none());
                assert_eq!(owner.owner_identity().unwrap(), before);
                commit.exported_root
            } else {
                install_placeholder_writer(
                    &domain,
                    &mut owner,
                    OwnedBitstringBytes::try_from_vec(bytes.clone(), bits).unwrap(),
                    None,
                )
            };
            assert_eq!(
                active_writable_state(&owner, writer),
                (Some(1), 1, true, true, expected_charge, bytes.clone())
            );
            let expected_words = 2 + usize::try_from(bits.div_ceil(64)).unwrap();
            assert_eq!(
                owner.heap_word_observation().young_words,
                semantic_before.young_words + expected_words
            );
            owner.finalize_fresh_writable_binary(writer).unwrap();
            assert_eq!(
                owner.heap_word_observation().young_words,
                semantic_before.young_words + expected_words
            );
            assert_eq!(
                active_writable_state(&owner, writer),
                (Some(1), 1, false, false, expected_charge, bytes.clone())
            );
            owner
                .with_term_ref(&domain.lease, writer, |term| {
                    assert_eq!(term.bitstring_bit_len().unwrap(), Some(bits));
                })
                .unwrap();
            if let Some(root) = retained {
                owner
                    .with_term_ref(&domain.lease, root, |term| {
                        assert_eq!(term.tuple_arity().unwrap(), Some(1));
                        term.with_tuple_element(0, |value| assert_eq!(value.as_small(), Some(37)))
                            .unwrap()
                            .unwrap();
                    })
                    .unwrap();
            }
            if let Some(sibling) = retained {
                // The completed writer remains an original inventory root
                // while its inline destination allocation can still retry.
                let roots = Box::new([writer, sibling]);
                let failure = match owner
                    .collect_stopped_with_fault(roots.clone(), RelocationFaultPoint::BeforeSwap)
                {
                    Err(failure) => failure,
                    Ok(_) => {
                        panic!("finalized roots must encounter the armed relocation fault")
                    }
                };
                assert_eq!(failure.roots.as_ref(), roots.as_ref());
                assert_eq!(
                    active_writable_state(&failure.owner, writer),
                    (Some(1), 1, false, false, expected_charge, bytes.clone())
                );
                let collected =
                    failure
                        .owner
                        .collect_stopped(failure.roots)
                        .unwrap_or_else(|failure| {
                            panic!("completed source retry: {:?}", failure.rejection)
                        });
                owner = collected.owner;
                let writer = collected.roots[0];
                let sibling = collected.roots[1];
                assert_eq!(
                    active_writable_state(&owner, writer),
                    (Some(1), 1, false, false, expected_charge, bytes.clone())
                );
                let plan = owner
                    .with_term_ref(&domain.lease, writer, |term| {
                        let source = term.prepare_binary_match_source().unwrap().unwrap();
                        PreparedTermBuildPlan::build(0, |builder, _| {
                            let value = builder.binary_match_value(
                                &source,
                                &PreparedResidentBinaryMatchValue::Binary {
                                    bit_start: 0,
                                    bit_len: source.bit_end(),
                                },
                            )?;
                            builder.select_result(value)
                        })
                        .unwrap()
                    })
                    .unwrap()
                    .prepare_same_vm_process_term_build(
                        |_atom| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([]))
                            .unwrap(),
                    )
                    .unwrap();
                let commit = owner
                    .install_prepared_term_build(
                        &domain.lease,
                        Box::new([writer, sibling]),
                        RegionSetFragmentInstallVHeapBase::default(),
                        plan,
                    )
                    .unwrap();
                let roots = commit
                    .rewritten_existing_roots
                    .unwrap_or_else(|| Box::new([writer, sibling]));
                owner
                    .with_term_ref(&domain.lease, commit.exported_root, |term| {
                        let source = term.prepare_binary_match_source().unwrap().unwrap();
                        let PreparedResidentBinaryMatchBacking::Inline(payload) = &source.backing
                        else {
                            panic!("the completed small destination must use inline storage");
                        };
                        assert_eq!(payload.bytes, bytes);
                        assert_eq!(source.bit_end(), bits);
                    })
                    .unwrap();
                owner
                    .with_term_ref(&domain.lease, roots[1], |term| {
                        term.with_tuple_element(0, |value| assert_eq!(value.as_small(), Some(37)))
                            .unwrap()
                            .unwrap();
                    })
                    .unwrap();
            }
            owner.close();
        }
    }

    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let writer = install_placeholder_writer(
        &domain,
        &mut owner,
        OwnedBitstringBytes::try_from_vec(vec![0xa5], 8).unwrap(),
        None,
    );
    owner.finalize_fresh_writable_binary(writer).unwrap();
    let commit = owner
        .install_active_writable_append(
            &domain.lease,
            Box::new([writer]),
            0,
            OwnedBitstringBytes::try_from_vec(vec![0x5a], 8).unwrap(),
            RegionSetWritableAppendMode::Checked,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    assert_eq!(commit.copied_bits, 8);
    assert_eq!(
        active_writable_state(&owner, commit.exported_root),
        (Some(1), 1, true, true, 256, vec![0xa5, 0x5a])
    );
    owner.close();
}

#[test]
fn activated_placeholder_seed_preserves_checked_and_private_capacity_laws() {
    let domain = Domain::new();
    for (mode, bytes, bits, expected_charge) in [
        (RegionSetWritableAppendMode::Checked, vec![0xa5], 8, 256),
        (RegionSetWritableAppendMode::Private, Vec::new(), 0, 0),
        (RegionSetWritableAppendMode::Private, vec![0xa5], 8, 2),
    ] {
        let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let writer = install_placeholder_writer(
            &domain,
            &mut owner,
            OwnedBitstringBytes::try_from_vec(bytes.clone(), bits).unwrap(),
            Some(mode),
        );
        assert_eq!(
            active_writable_state(&owner, writer),
            (Some(1), 1, true, true, expected_charge, bytes)
        );
        owner.close();
    }
}

#[test]
fn active_writable_large_subwindow_reads_without_pin_and_match_admission_pins() {
    let domain = Domain::new();
    let bytes = (0_u8..66).collect::<Vec<_>>();
    let (mut owner, active, leased) = active_writable_fixture(&domain, 256, &bytes, 528);

    assert_eq!(
        owner
            .with_owner_term_ref(active, |binary| binary.as_binary_bytes().unwrap())
            .unwrap(),
        Some(bytes.clone())
    );
    assert_eq!(
        owner
            .with_owner_term_ref(leased, |binary| binary.as_binary_bytes().unwrap())
            .unwrap(),
        Some(bytes[1..].to_vec())
    );
    let (active_epoch, descriptor_epoch, writable, writer_current, charge, _) =
        active_writable_state(&owner, active);
    assert_eq!(active_epoch, Some(1));
    assert_eq!(descriptor_epoch, 1);
    assert!(writable);
    assert!(writer_current);
    assert_eq!(charge, 256);
    let (leased_epoch, leased_descriptor_epoch, leased_writable, writer_current, _, _) =
        active_writable_state(&owner, leased);
    assert_eq!(
        leased_epoch, None,
        "a subwindow never gains writer authority"
    );
    assert_eq!(leased_descriptor_epoch, descriptor_epoch);
    assert!(leased_writable, "subbinary creation does not pin its owner");
    assert!(
        !writer_current,
        "a leased reader never qualifies as a writer"
    );

    assert!(owner.pin_writable_binary_for_match_context(leased).unwrap());
    let (stale_epoch, pinned_epoch, writable, writer_current, pinned_charge, pinned_bytes) =
        active_writable_state(&owner, active);
    assert_eq!(stale_epoch, Some(1));
    assert_eq!(pinned_epoch, 1);
    assert!(!writable);
    assert!(!writer_current);
    assert_eq!(pinned_charge, 66);
    let core = owner.live_header().unwrap();
    assert_eq!(core.physical_binary_stock.young_words, 66 / BEAM_WORD_BYTES);
    assert_eq!(
        core.cold[0].record.binary_lease().policy_credited_words(),
        256 / BEAM_WORD_BYTES
    );
    assert_eq!(pinned_bytes, bytes);
    assert_eq!(
        owner
            .with_owner_term_ref(active, |binary| binary.as_binary_bytes().unwrap())
            .unwrap(),
        Some(bytes.clone()),
        "pinning removes writer authority without invalidating an old ACTIVE reader"
    );
    assert_eq!(
        owner
            .with_owner_term_ref(leased, |binary| binary.as_binary_bytes().unwrap())
            .unwrap(),
        Some(bytes[1..].to_vec())
    );
    owner.close();
}

#[test]
fn active_writable_fragment_detach_faults_restore_and_success_pins_persistently() {
    let domain = Domain::new();
    let bytes = vec![0xa5; 65];
    let (mut owner, active, _) = active_writable_fixture(&domain, 256, &bytes, 520);

    for fault in [
        RegionSetFragmentDetachFaultPoint::BinaryCarrierIndexAllocation,
        RegionSetFragmentDetachFaultPoint::ManifestPlanAllocation,
        RegionSetFragmentDetachFaultPoint::AfterManifestOwnerClone(1),
        RegionSetFragmentDetachFaultPoint::RootBackingAllocation,
        RegionSetFragmentDetachFaultPoint::SegmentBackingAllocation,
        RegionSetFragmentDetachFaultPoint::LifecycleManifestAllocation,
        RegionSetFragmentDetachFaultPoint::LifecycleAfterJoin,
        RegionSetFragmentDetachFaultPoint::LifecycleSealPublication,
    ] {
        assert!(
            owner
                .detach_fragment_root_batch_with_fault(&domain.lease, &[active], fault)
                .is_err()
        );
        let (window_epoch, descriptor_epoch, writable, writer_current, charge, observed) =
            active_writable_state(&owner, active);
        assert_eq!(window_epoch, Some(1));
        assert_eq!(descriptor_epoch, 1);
        assert!(writable, "fault {fault:?} must restore writer authority");
        assert!(writer_current);
        assert_eq!(charge, 256);
        assert_eq!(observed, bytes);
    }

    let detached = owner
        .detach_fragment_root_batch_for_test(&domain.lease, &[active])
        .result
        .unwrap();
    let (window_epoch, descriptor_epoch, writable, writer_current, charge, observed) =
        active_writable_state(&owner, active);
    assert_eq!(window_epoch, Some(1));
    assert_eq!(descriptor_epoch, 1);
    assert!(!writable);
    assert!(!writer_current);
    assert_eq!(charge, 65);
    assert_eq!(observed, bytes);
    drop(detached.fragment);
    let (window_epoch, descriptor_epoch, writable, writer_current, charge, observed) =
        active_writable_state(&owner, active);
    assert_eq!(window_epoch, Some(1));
    assert_eq!(descriptor_epoch, 1);
    assert!(
        !writable,
        "dropping the exported alias never reactivates its source"
    );
    assert!(!writer_current);
    assert_eq!(charge, 65);
    assert_eq!(observed, bytes);
    owner.close();
}

#[test]
fn active_writable_current_append_relocates_before_infallible_mutation_and_conserves_faults() {
    let domain = Domain::new();
    let bytes = (0_u8..65).collect::<Vec<_>>();

    // Reserve a physical tail once, then prove fitting append preserves
    // all published source coordinates and their entry extents.
    let (fitting_owner, active, leased) = active_writable_fixture(&domain, 256, &bytes, 520);
    let before_miss = fitting_owner.root_scan_identity(&domain.lease).unwrap();
    let mut fitting_owner = fitting_owner;
    let (_local_roots, retained_tail) = fitting_owner
        .try_install_nonmoving_active_writable_append(
            &domain.lease,
            Box::new([active]),
            0,
            OwnedBitstringBytes::try_from_vec(vec![0xaa], 8).unwrap(),
            RegionSetWritableAppendMode::Private,
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 256 / BEAM_WORD_BYTES,
                old_binary_words: 0,
            },
        )
        .unwrap()
        .unwrap_err();
    assert_eq!(retained_tail.bytes, vec![0xaa]);
    assert_eq!(retained_tail.bit_len, 8);
    assert!(
        before_miss.same_publication(&fitting_owner.root_scan_identity(&domain.lease).unwrap())
    );
    assert_eq!(active_writable_state(&fitting_owner, active).0, Some(1));
    drop(retained_tail);
    let grown = fitting_owner
        .grow_stopped(
            Box::new([active, leased]),
            B5Growth {
                young_capacity: 64,
                old_capacity: 0,
                cold_capacity: 1,
            },
        )
        .ok()
        .expect("reserve a fitting writable descriptor tail");
    let mut fitting_owner = grown.owner;
    let fitting_roots = grown.roots;
    let before = fitting_owner.root_scan_identity(&domain.lease).unwrap();
    let commit = fitting_owner
        .try_install_nonmoving_active_writable_append(
            &domain.lease,
            Box::new([fitting_roots[0]]),
            0,
            OwnedBitstringBytes::try_from_vec(vec![0x5a], 8).unwrap(),
            RegionSetWritableAppendMode::Private,
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 256 / BEAM_WORD_BYTES,
                old_binary_words: 0,
            },
        )
        .unwrap()
        .unwrap_or_else(|_| panic!("the qualified lexical source fits its reserved tail"));
    assert!(commit.rewritten_existing_roots.is_none());
    assert!(before.same_publication(&fitting_owner.root_scan_identity(&domain.lease).unwrap()));
    assert_eq!(commit.copied_bits, 0);
    assert_eq!(commit.replacement_young_binary_words, 256 / BEAM_WORD_BYTES);
    assert_eq!(commit.replacement_old_binary_words, 0);
    assert!(!commit.retirement_incident);
    for &root in fitting_roots.iter() {
        assert_eq!(
            fitting_owner
                .with_owner_term_ref(root, |binary| binary.as_binary_bytes().unwrap())
                .unwrap(),
            Some(bytes.clone()),
            "fitting append preserves each original alias and its extent"
        );
    }
    let mut expected = bytes.clone();
    expected.push(0x5a);
    assert_eq!(
        active_writable_state(&fitting_owner, fitting_roots[0]),
        (Some(1), 2, true, false, 256, expected.clone())
    );
    assert_eq!(
        active_writable_state(&fitting_owner, commit.exported_root),
        (Some(2), 2, true, true, 256, expected.clone())
    );
    let prior_writer = commit.exported_root;
    let prior_bytes = expected.clone();
    let tail = vec![0x6b; 300];
    let growth = fitting_owner
        .install_active_writable_append(
            &domain.lease,
            Box::new([fitting_roots[0], fitting_roots[1], prior_writer]),
            2,
            OwnedBitstringBytes::try_from_vec(tail.clone(), 2400).unwrap(),
            RegionSetWritableAppendMode::Private,
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: commit.replacement_young_binary_words,
                old_binary_words: 0,
            },
        )
        .unwrap();
    assert!(growth.rewritten_existing_roots.is_none());
    assert!(before.same_publication(&fitting_owner.root_scan_identity(&domain.lease).unwrap()));
    assert_eq!(growth.copied_bits, 528);
    assert_eq!(growth.replacement_young_binary_words, 732 / BEAM_WORD_BYTES);
    assert_eq!(growth.replacement_old_binary_words, 0);
    assert!(!growth.retirement_incident);
    for &root in fitting_roots.iter() {
        assert_eq!(
            fitting_owner
                .with_owner_term_ref(root, |binary| binary.as_binary_bytes().unwrap())
                .unwrap(),
            Some(bytes.clone())
        );
    }
    assert_eq!(
        fitting_owner
            .with_owner_term_ref(prior_writer, |binary| binary.as_binary_bytes().unwrap())
            .unwrap(),
        Some(prior_bytes.clone()),
        "backing growth preserves the prior writer's published extent"
    );
    let mut grown_bytes = prior_bytes;
    grown_bytes.extend(tail);
    assert_eq!(
        active_writable_state(&fitting_owner, prior_writer),
        (Some(2), 3, true, false, 732, grown_bytes.clone())
    );
    assert_eq!(
        active_writable_state(&fitting_owner, growth.exported_root),
        (Some(3), 3, true, true, 732, grown_bytes)
    );
    fitting_owner.close();

    let (mut growth_owner, growth_active, _) = active_writable_fixture(&domain, 65, &bytes, 520);
    let growth_roots = Box::new([growth_active]);
    arm_active_writable_allocation_fault();
    let failure = growth_owner
        .install_active_writable_append(
            &domain.lease,
            growth_roots.clone(),
            0,
            OwnedBitstringBytes::try_from_vec(vec![0x5a], 8).unwrap(),
            RegionSetWritableAppendMode::Private,
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 65 / BEAM_WORD_BYTES,
                old_binary_words: 0,
            },
        )
        .unwrap_err();
    assert_eq!(failure.existing_roots.as_ref(), growth_roots.as_ref());
    assert_eq!(failure.tail.bytes, vec![0x5a]);
    assert_eq!(failure.tail.bit_len, 8);
    assert_eq!(
        failure.rejection,
        RegionSetWritableAppendRejection::Build(RegionSetTermBuildRejection::Allocation)
    );
    assert_eq!(
        active_writable_state(&growth_owner, growth_active),
        (Some(1), 1, true, true, 65, bytes.clone())
    );
    growth_owner.close();

    let (mut owner, active, leased) = active_writable_fixture(&domain, 256, &bytes, 520);
    let roots = Box::new([active, leased]);
    let zero = owner
        .install_active_writable_append(
            &domain.lease,
            roots.clone(),
            0,
            OwnedBitstringBytes::try_from_vec(Vec::new(), 0).unwrap(),
            RegionSetWritableAppendMode::Checked,
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 256 / BEAM_WORD_BYTES,
                old_binary_words: 0,
            },
        )
        .unwrap();
    assert!(zero.rewritten_existing_roots.is_none());
    assert_eq!(zero.exported_root, active);
    assert_eq!(zero.copied_bits, 0);
    assert_eq!(
        active_writable_state(&owner, active),
        (Some(1), 1, true, true, 256, bytes.clone())
    );

    let capacity_failure = owner
        .install_active_writable_append(
            &domain.lease,
            roots.clone(),
            0,
            OwnedBitstringBytes::try_from_vec(vec![0x5a], 8).unwrap(),
            RegionSetWritableAppendMode::Private,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap_err();
    assert_eq!(capacity_failure.existing_roots.as_ref(), roots.as_ref());
    assert_eq!(capacity_failure.tail.bytes, vec![0x5a]);
    assert_eq!(capacity_failure.tail.bit_len, 8);
    assert_eq!(
        capacity_failure.rejection,
        RegionSetWritableAppendRejection::Build(RegionSetTermBuildRejection::Capacity)
    );
    assert_eq!(
        active_writable_state(&owner, active),
        (Some(1), 1, true, true, 256, bytes.clone())
    );

    let commit = owner
        .install_active_writable_append(
            &domain.lease,
            roots,
            0,
            OwnedBitstringBytes::try_from_vec(vec![0x5a], 8).unwrap(),
            RegionSetWritableAppendMode::Private,
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 256 / BEAM_WORD_BYTES,
                old_binary_words: 0,
            },
        )
        .unwrap();
    assert_eq!(commit.copied_bits, 0);
    assert_eq!(commit.replacement_young_binary_words, 256 / BEAM_WORD_BYTES);
    assert!(!commit.retirement_incident);
    let rewritten = commit
        .rewritten_existing_roots
        .expect("a nonzero append relocates the complete root inventory");
    assert_eq!(
        active_writable_state(&owner, rewritten[0]),
        (Some(1), 2, true, false, 256, {
            let mut expected = bytes.clone();
            expected.push(0x5a);
            expected
        })
    );
    assert_eq!(
        owner
            .with_owner_term_ref(rewritten[0], |binary| binary.as_binary_bytes().unwrap())
            .unwrap(),
        Some(bytes.clone()),
        "the relocated source alias keeps its entry extent"
    );
    assert_eq!(
        owner
            .with_owner_term_ref(rewritten[1], |binary| binary.as_binary_bytes().unwrap())
            .unwrap(),
        Some(bytes.clone()),
        "a leased source alias stays readable at its entry extent"
    );
    let mut expected = bytes;
    expected.push(0x5a);
    assert_eq!(
        owner
            .with_owner_term_ref(commit.exported_root, |binary| {
                binary.as_binary_bytes().unwrap()
            })
            .unwrap(),
        Some(expected.clone())
    );
    assert_eq!(
        active_writable_state(&owner, commit.exported_root),
        (Some(2), 2, true, true, 256, expected)
    );
    owner.close();
}

#[test]
fn active_writable_shared_current_append_uses_reserved_tail_with_cow() {
    let domain = Domain::new();
    let bytes = (0_u8..65).collect::<Vec<_>>();
    let mut binary_owner = BinaryOwnerLease::try_active_writable(256).unwrap();
    binary_owner
        .append_active_writable(&bytes, 520, None)
        .unwrap();
    let snapshot = binary_owner.clone_pinned_exact().unwrap();
    assert!(!binary_owner.active_writable_is_uniquely_owned());
    let descriptor =
        ResidentBinaryLeaseDescriptor::from_seeded_active_writable(binary_owner).unwrap();
    let mut young = FreshDirectInput::empty();
    let active_index = append_direct_object(
        &mut young,
        active_writable_binary_words(
            ObjectKind::Binary,
            0,
            520,
            descriptor.writable_epoch,
            1,
            DescriptorSlotGeneration::INITIAL,
        ),
    );
    let leased_index = append_direct_object(
        &mut young,
        leased_binary_words(
            ObjectKind::Binary,
            0,
            520,
            1,
            DescriptorSlotGeneration::INITIAL,
        ),
    );
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young,
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![Some(ResidentDescriptorInput::BinaryLease(descriptor))]
                .into_boxed_slice(),
            descriptor_capacity: 1,
        },
    )
    .expect("the shared writable fixture has one coherent lease and two read windows");
    let active = owner
        .direct_execution_word_for_test(DirectSpace::Young, active_index, DirectKind::Boxed)
        .unwrap();
    let leased = owner
        .direct_execution_word_for_test(DirectSpace::Young, leased_index, DirectKind::Boxed)
        .unwrap();
    let grown = owner
        .grow_stopped(
            Box::new([active, leased]),
            B5Growth {
                young_capacity: 64,
                old_capacity: 0,
                cold_capacity: 1,
            },
        )
        .unwrap_or_else(|failure| {
            panic!("reserve the writable alias tail: {:?}", failure.rejection)
        });
    let mut owner = grown.owner;
    let roots = grown.roots;
    let before = owner.root_scan_identity(&domain.lease).unwrap();
    assert!(active_writable_state(&owner, roots[0]).3);

    arm_active_writable_allocation_fault();
    let failed = owner
        .try_install_nonmoving_active_writable_append(
            &domain.lease,
            Box::new([roots[0]]),
            0,
            OwnedBitstringBytes::try_from_vec(vec![0x5a], 8).unwrap(),
            RegionSetWritableAppendMode::Private,
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 256 / BEAM_WORD_BYTES,
                old_binary_words: 0,
            },
        )
        .err()
        .expect("the shared current source reaches the armed COW allocation fault");
    assert_eq!(failed.existing_roots.as_ref(), &[roots[0]]);
    assert_eq!(failed.tail.bytes, vec![0x5a]);
    assert_eq!(failed.tail.bit_len, 8);
    assert_eq!(
        failed.rejection,
        RegionSetWritableAppendRejection::Build(RegionSetTermBuildRejection::Allocation)
    );
    assert!(before.same_publication(&owner.root_scan_identity(&domain.lease).unwrap()));
    assert_eq!(active_writable_state(&owner, roots[0]).0, Some(1));
    assert_eq!(active_writable_state(&owner, roots[0]).1, 1);
    assert_eq!(snapshot.accessible_bit_len(), Some(520));
    assert_eq!(snapshot.accessible_bytes(), bytes.as_slice());

    let commit = owner
        .try_install_nonmoving_active_writable_append(
            &domain.lease,
            Box::new([roots[0]]),
            0,
            OwnedBitstringBytes::try_from_vec(vec![0x5a], 8).unwrap(),
            RegionSetWritableAppendMode::Private,
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 256 / BEAM_WORD_BYTES,
                old_binary_words: 0,
            },
        )
        .unwrap()
        .unwrap_or_else(|_| panic!("the qualified shared source fits its reserved tail"));
    assert!(commit.rewritten_existing_roots.is_none());
    assert!(before.same_publication(&owner.root_scan_identity(&domain.lease).unwrap()));
    assert_eq!(commit.copied_bits, 520);
    assert_eq!(commit.replacement_young_binary_words, 256 / BEAM_WORD_BYTES);
    assert_eq!(commit.replacement_old_binary_words, 0);
    assert!(!commit.retirement_incident);
    assert_eq!(snapshot.accessible_bit_len(), Some(520));
    assert_eq!(snapshot.accessible_bytes(), bytes.as_slice());
    for &root in roots.iter() {
        assert_eq!(
            owner
                .with_owner_term_ref(root, |binary| binary.as_binary_bytes().unwrap())
                .unwrap(),
            Some(bytes.clone()),
            "old direct aliases keep their original bytes and extents"
        );
    }
    let mut expected = bytes.clone();
    expected.push(0x5a);
    assert_eq!(
        active_writable_state(&owner, roots[0]),
        (Some(1), 2, true, false, 256, expected.clone())
    );
    assert_eq!(
        active_writable_state(&owner, commit.exported_root),
        (Some(2), 2, true, true, 256, expected)
    );
    owner.close();
}

#[test]
fn active_writable_phase_one_keeps_suffix_unpublished_until_exact_finish() {
    let domain = Domain::new();
    let bytes = vec![0xa5; 65];
    let (mut owner, active, leased) = active_writable_fixture(&domain, 256, &bytes, 520);
    let commit = owner
        .install_active_writable_append(
            &domain.lease,
            Box::new([active, leased]),
            0,
            OwnedBitstringBytes::try_from_vec(vec![0], 8).unwrap(),
            RegionSetWritableAppendMode::Private,
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 256 / BEAM_WORD_BYTES,
                old_binary_words: 0,
            },
        )
        .unwrap();
    let rewritten = commit
        .rewritten_existing_roots
        .as_ref()
        .expect("phase one relocates the complete roots");
    assert_eq!(
        owner
            .with_owner_term_ref(commit.exported_root, |binary| {
                binary.as_binary_bytes().unwrap()
            })
            .unwrap()
            .unwrap()
            .last(),
        Some(&0),
        "phase one publishes no caller tail byte"
    );
    assert_eq!(
        owner.finish_active_writable_tail(
            rewritten[0],
            520,
            &OwnedBitstringBytes::try_from_vec(vec![0x5a], 8).unwrap(),
        ),
        Err(RegionSetWritableTailFinishRejection::InvalidWriter),
        "a relocated source alias cannot finish the new writer"
    );
    owner
        .finish_active_writable_tail(
            commit.exported_root,
            520,
            &OwnedBitstringBytes::try_from_vec(vec![0x5a], 8).unwrap(),
        )
        .unwrap();
    let mut expected = bytes;
    expected.push(0x5a);
    assert_eq!(
        owner
            .with_owner_term_ref(commit.exported_root, |binary| {
                binary.as_binary_bytes().unwrap()
            })
            .unwrap(),
        Some(expected)
    );
    owner.close();
}

#[test]
fn active_writable_stale_and_pinned_fallbacks_copy_without_source_mutation() {
    let domain = Domain::new();
    let bytes = (0_u8..65).collect::<Vec<_>>();

    let (mut pinned_owner, pinned, pinned_alias) =
        active_writable_fixture(&domain, 256, &bytes, 520);
    assert!(
        pinned_owner
            .pin_writable_binary_for_match_context(pinned_alias)
            .unwrap()
    );
    let private = pinned_owner
        .install_active_writable_append(
            &domain.lease,
            Box::new([pinned, pinned_alias]),
            0,
            OwnedBitstringBytes::try_from_vec(vec![0xa0], 3).unwrap(),
            RegionSetWritableAppendMode::Private,
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 65 / BEAM_WORD_BYTES,
                old_binary_words: 0,
            },
        )
        .unwrap();
    assert_eq!(private.copied_bits, 520);
    assert_eq!(
        private.replacement_young_binary_words,
        65 / BEAM_WORD_BYTES + 132 / BEAM_WORD_BYTES
    );
    let private_roots = private.rewritten_existing_roots.unwrap();
    assert_eq!(
        active_writable_state(&pinned_owner, private_roots[0]),
        (Some(1), 1, false, false, 65, bytes.clone()),
        "private fallback never reactivates or mutates the pinned source"
    );
    let mut private_bytes = bytes.clone();
    private_bytes.push(0xa0);
    assert_eq!(
        active_writable_state(&pinned_owner, private.exported_root),
        (Some(1), 1, true, true, 132, private_bytes)
    );
    pinned_owner.close();

    let (mut stale_owner, active, leased) = active_writable_fixture(&domain, 256, &bytes, 520);
    let first = stale_owner
        .install_active_writable_append(
            &domain.lease,
            Box::new([active, leased]),
            0,
            OwnedBitstringBytes::try_from_vec(vec![0x5a], 8).unwrap(),
            RegionSetWritableAppendMode::Private,
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 256 / BEAM_WORD_BYTES,
                old_binary_words: 0,
            },
        )
        .unwrap();
    let first_roots = first.rewritten_existing_roots.unwrap();
    let stale = first_roots[0];
    let leased = first_roots[1];
    let current = first.exported_root;
    let checked = stale_owner
        .install_active_writable_append(
            &domain.lease,
            Box::new([stale, leased, current]),
            0,
            OwnedBitstringBytes::try_from_vec(vec![0x80], 1).unwrap(),
            RegionSetWritableAppendMode::Checked,
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 256 / BEAM_WORD_BYTES,
                old_binary_words: 0,
            },
        )
        .unwrap();
    assert_eq!(checked.copied_bits, 520);
    assert_eq!(
        checked.replacement_young_binary_words,
        2 * (256 / BEAM_WORD_BYTES)
    );
    let checked_roots = checked.rewritten_existing_roots.unwrap();
    let mut current_bytes = bytes.clone();
    current_bytes.push(0x5a);
    assert_eq!(
        active_writable_state(&stale_owner, checked_roots[0]),
        (Some(1), 2, true, false, 256, current_bytes.clone()),
        "copying a stale window does not change its shared current descriptor"
    );
    assert_eq!(
        active_writable_state(&stale_owner, checked_roots[2]),
        (Some(2), 2, true, true, 256, current_bytes),
        "the existing current writer remains current after stale fallback"
    );
    let mut checked_bytes = bytes;
    checked_bytes.push(0x80);
    assert_eq!(
        active_writable_state(&stale_owner, checked.exported_root),
        (Some(1), 1, true, true, 256, checked_bytes)
    );
    stale_owner.close();
}

#[test]
fn active_writable_seeded_append_uses_vacant_tail_and_preserves_roots() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let initial = LiveB5Source::open(&owner).unwrap().descriptor;
    let grown = owner
        .grow_stopped_inner(
            Some(&domain.lease),
            Box::new([]),
            B5Growth {
                young_capacity: initial.young_capacity + 16,
                old_capacity: initial.old_capacity,
                cold_capacity: initial.cold_capacity + 4,
            },
            RelocationFaultSelector::default(),
        )
        .unwrap_or_else(|failure| panic!("seeded append reserve: {:?}", failure.rejection));
    owner = grown.owner;

    let source_bytes = vec![0x12, 0x34, 0x56, 0x78, 0x9a];
    let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let source = builder.binary(OwnedBinaryBytes::from_vec(source_bytes.clone()))?;
        builder.select_result(source)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_atom| -> Result<AtomIndex, core::convert::Infallible> {
            unreachable!("the inline source contains no atoms")
        },
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let source = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap()
        .exported_root;
    let compound_plan = PreparedTermBuildPlan::build(1, |builder, roots| {
        let source = builder.existing(roots.get(0).unwrap())?;
        let small = builder.small(37)?;
        let compound = builder.tuple(&[source, small])?;
        builder.select_result(compound)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_atom| -> Result<AtomIndex, core::convert::Infallible> {
            unreachable!("the compound root contains no atoms")
        },
        TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([0])).unwrap(),
    )
    .unwrap();
    let compound = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([source]),
            RegionSetFragmentInstallVHeapBase::default(),
            compound_plan,
        )
        .unwrap();
    let source = compound
        .rewritten_existing_roots
        .map_or(source, |rewritten| rewritten[0]);
    let other_root = compound.exported_root;
    let roots = Box::new([source, other_root]);
    let owner_identity = owner.owner_identity().unwrap();

    let commit = owner
        .install_active_writable_append(
            &domain.lease,
            roots,
            0,
            OwnedBitstringBytes::try_from_vec(vec![0xa0], 3).unwrap(),
            RegionSetWritableAppendMode::Checked,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();

    assert!(commit.rewritten_existing_roots.is_none());
    assert_eq!(owner.owner_identity().unwrap(), owner_identity);
    assert_eq!(commit.copied_bits, 40);
    assert_eq!(commit.replacement_young_binary_words, 256 / BEAM_WORD_BYTES);
    assert_eq!(commit.replacement_old_binary_words, 0);
    assert_eq!(
        built_bitstring_snapshot(&owner, source),
        (ObjectKind::Binary, 40, source_bytes.clone(), false),
        "the original inline root stays at its original word and bytes"
    );
    owner
        .with_owner_term_ref(other_root, |tuple| {
            assert_eq!(tuple.tuple_arity().unwrap(), Some(2));
            tuple
                .with_tuple_element(0, |child| assert_eq!(child.word, source))
                .unwrap()
                .unwrap();
            tuple
                .with_tuple_element(1, |child| assert_eq!(child.as_small(), Some(37)))
                .unwrap()
                .unwrap();
        })
        .unwrap();
    let mut result_bytes = source_bytes;
    result_bytes.push(0xa0);
    assert_eq!(
        built_bitstring_snapshot(&owner, commit.exported_root),
        (ObjectKind::BitBinary, 43, result_bytes, true),
        "the fresh active result is published into the existing vacant tail"
    );
    owner.close();
}

#[test]
fn active_writable_inline_nonword_fallback_is_fallible_and_source_conserving() {
    let domain = Domain::new();
    let source_bytes = vec![1, 2, 3, 4, 5];
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let source = builder.binary(OwnedBinaryBytes::from_vec(source_bytes.clone()))?;
        builder.select_result(source)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_atom| -> Result<AtomIndex, core::convert::Infallible> {
            unreachable!("the inline source contains no atoms")
        },
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let source = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap()
        .exported_root;
    assert_eq!(
        built_binary_snapshot(&owner, source),
        (source_bytes.clone(), false)
    );

    arm_active_writable_allocation_fault();
    let roots = Box::new([source]);
    let failure = owner
        .install_active_writable_append(
            &domain.lease,
            roots.clone(),
            0,
            OwnedBitstringBytes::try_from_vec(vec![0xa0], 3).unwrap(),
            RegionSetWritableAppendMode::Checked,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap_err();
    assert_eq!(failure.existing_roots.as_ref(), roots.as_ref());
    assert_eq!(failure.tail.bytes, vec![0xa0]);
    assert_eq!(failure.tail.bit_len, 3);
    assert_eq!(
        failure.rejection,
        RegionSetWritableAppendRejection::Build(RegionSetTermBuildRejection::Allocation)
    );
    assert_eq!(
        built_binary_snapshot(&owner, source),
        (source_bytes.clone(), false)
    );

    let success = owner
        .install_active_writable_append(
            &domain.lease,
            roots,
            0,
            OwnedBitstringBytes::try_from_vec(vec![0xa0], 3).unwrap(),
            RegionSetWritableAppendMode::Checked,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    assert_eq!(success.copied_bits, 40);
    assert_eq!(
        success.replacement_young_binary_words,
        256 / BEAM_WORD_BYTES
    );
    let rewritten = success.rewritten_existing_roots.unwrap();
    assert_eq!(
        built_binary_snapshot(&owner, rewritten[0]),
        (source_bytes.clone(), false)
    );
    let mut result_bytes = source_bytes;
    result_bytes.push(0xa0);
    assert_eq!(
        active_writable_state(&owner, success.exported_root),
        (Some(1), 1, true, true, 256, result_bytes)
    );
    owner.close();
}

#[test]
fn active_writable_stopped_collection_preserves_epoch_or_restores_exact_source() {
    let domain = Domain::new();
    let bytes = (0_u8..65).collect::<Vec<_>>();

    for fault in [
        RelocationFaultPoint::BeforeAllocation,
        RelocationFaultPoint::AfterDescriptorRecord(1),
        RelocationFaultPoint::BeforeSwap,
    ] {
        let (owner, active, leased) = active_writable_fixture(&domain, 256, &bytes, 520);
        let roots = Box::new([active, leased]);
        let failure = match owner.collect_stopped_with_fault(roots.clone(), fault) {
            Err(failure) => failure,
            Ok(_) => panic!("collection fault {fault:?} must reject before publication"),
        };
        assert_eq!(failure.roots.as_ref(), roots.as_ref());
        assert_eq!(
            active_writable_state(&failure.owner, active),
            (Some(1), 1, true, true, 256, bytes.clone()),
            "collection fault {fault:?} restores the exact active source"
        );
        failure.owner.close();
    }

    let (owner, active, leased) = active_writable_fixture(&domain, 256, &bytes, 520);
    let success = match owner.collect_stopped(Box::new([active, leased])) {
        Ok(success) => success,
        Err(failure) => panic!(
            "canonical active roots must survive stopped collection: {:?}",
            failure.rejection
        ),
    };
    assert_eq!(success.report.reachable_descriptors, 1);
    assert_eq!(success.report.reachable_young_objects, 2);
    assert_eq!(
        active_writable_state(&success.owner, success.roots[0]),
        (Some(1), 1, true, true, 256, bytes.clone())
    );
    assert_eq!(
        success
            .owner
            .with_owner_term_ref(success.roots[1], |binary| {
                binary.as_binary_bytes().unwrap()
            })
            .unwrap(),
        Some(bytes)
    );
    success.owner.close();
}

#[test]
fn shared_binary_window_keeps_large_backing_and_copies_inline_head() {
    let domain = Domain::new();
    let source = (0..4096)
        .map(|index| (index % 251) as u8)
        .collect::<Vec<_>>();
    let backing = Arc::<[u8]>::from(source.clone());
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, move |builder, _roots| {
        let window = builder.shared_binary_window(backing, 100, 1000)?;
        builder.select_result(window)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let commit = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap();
    owner
        .with_owner_term_ref(commit.exported_root, |binary| {
            assert_eq!(
                binary.as_binary_bytes().unwrap(),
                Some(source[100..1100].to_vec())
            );
            assert_eq!(binary.bitstring_referenced_byte_size().unwrap(), Some(4096));
        })
        .unwrap();
    let binary_info = owner.collect_live_binary_process_info();
    assert_eq!(binary_info.len(), 1);
    assert_eq!(binary_info[0].1, 4096);
    assert_eq!(binary_info[0].2, 1);
    owner.close();

    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let backing = Arc::<[u8]>::from(vec![7; 100]);
    let plan = PreparedTermBuildPlan::build(0, move |builder, _roots| {
        let window = builder.shared_binary_window(backing, 8, 4)?;
        builder.select_result(window)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let commit = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap();
    owner
        .with_owner_term_ref(commit.exported_root, |binary| {
            assert_eq!(binary.as_binary_bytes().unwrap(), Some(vec![7; 4]));
            assert_eq!(binary.bitstring_referenced_byte_size().unwrap(), Some(4));
        })
        .unwrap();
    let binary_info = owner.collect_live_binary_process_info();
    assert!(binary_info.is_empty());
    owner.close();
}

#[test]
fn visible_match_slice_reuses_the_pinned_original_lease() {
    let domain = Domain::new();
    let bytes = vec![0xa5; 65];
    let (mut owner, active, _) = active_writable_fixture(&domain, 256, &bytes, 520);
    let source = owner
        .with_owner_term_ref(active, |term| {
            term.prepare_binary_match_source().unwrap().unwrap()
        })
        .unwrap();
    assert!(!source.root_alias_eligible);
    let context_plan = PreparedTermBuildPlan::build(1, |builder, roots| {
        let context = builder.binary_match_context_from_root(roots.get(0).unwrap(), &source)?;
        builder.select_result(context)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([0])).unwrap(),
    )
    .unwrap();
    let base = owner.scan_binary_vheap(&[active]).unwrap();
    let context_plan = match owner.try_install_prepared_term_tail_build(
        &domain.lease,
        &[active],
        context_plan,
        RegionSetFragmentInstallVHeapBase {
            young_binary_words: base.young_words,
            old_binary_words: base.old_words,
        },
    ) {
        Ok(Err(plan)) => plan,
        Ok(Ok(_)) => panic!("the full cold tail must request the moving installer"),
        Err((_, rejection)) => panic!("unexpected match preparation refusal: {rejection:?}"),
    };
    let (_, writer) = owner.active_writable_descriptor(active).unwrap();
    assert!(
        writer.writable_active,
        "a fitting-tail miss must not pin the writer"
    );
    let context = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([active]),
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: base.young_words,
                old_binary_words: base.old_words,
            },
            context_plan,
        )
        .unwrap();
    let context_word = context.exported_root;
    let source = owner
        .with_owner_term_ref(context_word, |term| {
            term.prepare_binary_match_source().unwrap().unwrap()
        })
        .unwrap();
    assert!(
        source.root_alias_eligible,
        "match start pins the original lease"
    );
    let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
        let value = builder.binary_match_value_from_root(
            roots.get(0).unwrap(),
            &source,
            &PreparedResidentBinaryMatchValue::Binary {
                bit_start: 0,
                bit_len: 520,
            },
        )?;
        builder.select_result(value)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([0])).unwrap(),
    )
    .unwrap();
    let base = owner.scan_binary_vheap(&[context_word]).unwrap();
    let output = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([context_word]),
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: base.young_words,
                old_binary_words: base.old_words,
            },
            plan,
        )
        .unwrap();
    let source = LiveB5Source::open(&owner).unwrap();
    let DecodedExecutionWord::Direct(reference) = output.exported_root.decode().unwrap() else {
        panic!("the extracted binary is a Direct window");
    };
    let (space, index, _) = source
        .direct_coordinate(reference, RelocationWordLocation::Root(0))
        .unwrap();
    let header = match source.word(space, index).unwrap().decode_control().unwrap() {
        ObjectStorageControl::Header(header) => header,
        _ => panic!("the extracted binary has a header"),
    };
    let window = source.validate_binary_window(space, index, header).unwrap();
    let lease = window.lease.unwrap();
    let rewritten_context = output
        .rewritten_existing_roots
        .as_ref()
        .map_or(context_word, |roots| roots[0]);
    let DecodedExecutionWord::External(context) = rewritten_context.decode().unwrap() else {
        panic!("the original context remains a resident descriptor");
    };
    let (_, _, context) = source
        .record_pointer(context.owner_slot() as usize - 1)
        .unwrap();
    let (_, _, context_window) = source
        .validated_match_context_window(context.match_context(), RelocationWordLocation::Root(0))
        .unwrap();
    let context_lease = context_window.lease.unwrap();
    assert_eq!(lease.slot_index, context_lease.slot_index);
    assert_eq!(lease.slot_generation, context_lease.slot_generation);
    assert_eq!(
        source
            .record_pointer(lease.slot_index)
            .unwrap()
            .2
            .binary_lease()
            .purpose(),
        BinaryLeasePurpose::Ordinary
    );
    assert_eq!(
        owner
            .with_owner_term_ref(output.exported_root, |term| term.as_binary_bytes().unwrap())
            .unwrap(),
        Some(bytes)
    );
    assert_heap_stock_matches_census(&owner);
    owner.close();
}

#[test]
fn fresh_inline_writer_finalizes_in_place_at_each_generation() {
    for length in [0_usize, 1, 64] {
        for minor_count in 0..=2 {
            let domain = Domain::new();
            let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
            let bytes = vec![0xa5; length];
            let mut roots = [install_placeholder_writer(
                &domain,
                &mut owner,
                OwnedBitstringBytes::try_from_vec(bytes.clone(), (length * 8) as u64).unwrap(),
                None,
            )];
            for _ in 0..minor_count {
                owner
                    .compact_stopped_roots(
                        &domain.lease,
                        RegionSetCollectionKind::Minor,
                        &mut roots,
                    )
                    .unwrap();
            }
            let writer = roots[0];
            owner.finalize_fresh_writable_binary(writer).unwrap();
            let before = owner.heap_word_observation();
            owner.finalize_fresh_inline_writer_in_place(writer).unwrap();
            assert_eq!(owner.heap_word_observation(), before);
            assert!(owner.finalize_fresh_inline_writer_in_place(writer).is_err());
            assert_eq!(owner.heap_word_observation(), before);
            assert_eq!(
                owner
                    .with_owner_term_ref(writer, |term| term.as_binary_bytes().unwrap())
                    .unwrap(),
                Some(bytes)
            );
            assert_heap_stock_matches_census(&owner);
            owner
                .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Full, &mut roots)
                .unwrap();
            assert_heap_stock_matches_census(&owner);
            owner.close();
        }
    }
}

#[test]
fn prepared_binary_bytes_retain_the_original_buffer_across_plan_refusal() {
    for length in [3, 64, 65, 257, 4096] {
        let mut bytes = vec![0xa5; length];
        let pointer = bytes.as_ptr();
        let capacity = bytes.capacity();
        crate::binary_storage::arm_prepared_owner_allocation_fault();
        assert!(matches!(
            RetainedBinaryRange::try_from_prepared_bytes_in_place(&mut bytes),
            Err(RegionSetTermBuildRejection::Allocation)
        ));
        assert_eq!(bytes.as_ptr(), pointer);
        assert_eq!(bytes.capacity(), capacity);
        assert_eq!(bytes, vec![0xa5; length]);
        let retained = RetainedBinaryRange::try_from_prepared_bytes_in_place(&mut bytes).unwrap();
        assert!(bytes.is_empty());
        assert_eq!(retained.bytes().as_ptr(), pointer);
        for _ in 0..2 {
            let refused = PreparedTermBuildPlan::build(0, |builder, _| {
                let _ = builder.prepared_binary_bytes(&retained)?;
                Err(RegionSetTermBuildRejection::Allocation)
            });
            assert!(matches!(
                refused,
                Err(RegionSetTermBuildRejection::Allocation)
            ));
            assert_eq!(retained.bytes().as_ptr(), pointer);
            assert_eq!(retained.bytes(), vec![0xa5; length]);
        }
        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let value = builder.prepared_binary_bytes(&retained)?;
            builder.select_result(value)
        })
        .unwrap();
        let TermBuildPlanRecipe::Graph(graph) = &plan.recipe else {
            panic!("binary graph");
        };
        let [
            TermBuildNode::Binary {
                payload: Some(payload),
                source,
                ..
            },
        ] = graph.nodes.as_slice()
        else {
            panic!("one ordinary binary payload");
        };
        assert_eq!(*source, TermBuildBinarySource::Refc);
        match payload {
            TermBuildBinaryPayload::Inline(payload) => {
                assert!(length <= 64);
                assert_eq!(payload.bytes, vec![0xa5; length]);
            }
            TermBuildBinaryPayload::Leased(payload) => {
                assert!(length > 64);
                assert_eq!(payload.owner.read().accessible_bytes().as_ptr(), pointer);
                assert_eq!(payload.owner.read().referenced_byte_size(), length);
            }
        }
    }
}

#[test]
fn incoming_and_export_selected_roots_leased_binary_tails_reuse_cold_slots_and_guard_vheap_overflow()
 {
    let domain = Domain::new();
    let mut sender = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let bytes = (0_usize..65_536)
        .map(|index| ((index * 17 + 3) & 0xff) as u8)
        .collect::<Vec<_>>();
    let base = RegionSetFragmentInstallVHeapBase::default();
    let full_plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let binary = builder.binary(OwnedBinaryBytes::from_vec(bytes.clone()))?;
        builder.select_result(binary)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let full = sender
        .install_prepared_term_build(&domain.lease, Box::new([]), base, full_plan)
        .unwrap();
    let source = sender
        .with_owner_term_ref(full.exported_root, |term| {
            term.prepare_binary_match_source().unwrap().unwrap()
        })
        .unwrap();
    let shared_pair_plan = PreparedTermBuildPlan::build(1, |builder, roots| {
        let root = roots.get(0).unwrap();
        let left = builder.binary_match_value_from_root(
            root,
            &source,
            &PreparedResidentBinaryMatchValue::Binary {
                bit_start: 0,
                bit_len: 16_384 * 8,
            },
        )?;
        let right = builder.binary_match_value_from_root(
            root,
            &source,
            &PreparedResidentBinaryMatchValue::Binary {
                bit_start: 16_384 * 8,
                bit_len: 49_152 * 8,
            },
        )?;
        let pair = builder.tuple(&[left, right])?;
        builder.select_result(pair)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([0])).unwrap(),
    )
    .unwrap();
    let shared_pair = sender
        .install_prepared_term_build(
            &domain.lease,
            Box::new([full.exported_root]),
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: full.replacement_young_binary_words,
                old_binary_words: full.replacement_old_binary_words,
            },
            shared_pair_plan,
        )
        .unwrap();
    let full_root = shared_pair
        .rewritten_existing_roots
        .as_ref()
        .map_or(full.exported_root, |roots| roots[0]);
    let owned_single = sender
        .detach_fragment_root_batch_for_test(&domain.lease, &[full_root])
        .result
        .unwrap()
        .fragment
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let make_shared_fragment = |sender: &mut RegionSetOwner| {
        sender
            .detach_fragment_root_batch_for_test(&domain.lease, &[shared_pair.exported_root])
            .result
            .unwrap()
            .fragment
    };

    let mut receiver = {
        let mut young = FreshDirectInput::empty();
        young.capacity = 512;
        RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young,
                old: FreshDirectInput::empty(),
                resident_descriptors: Box::new([]),
                descriptor_capacity: 4,
            },
        )
        .unwrap()
    };
    let anchor_plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let a = builder.small(42)?;
        let b = builder.small(99)?;
        let pair = builder.tuple(&[a, b])?;
        builder.select_result(pair)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let anchor = receiver
        .install_prepared_term_build(&domain.lease, Box::new([]), base, anchor_plan)
        .unwrap();
    let mut roots = [anchor.exported_root];
    for _ in 0..2 {
        receiver
            .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Minor, &mut roots)
            .unwrap();
    }
    let desc = LiveB5Source::open(&receiver).unwrap().descriptor;
    if desc.young_capacity < 512 || desc.old_capacity < 16 || desc.cold_capacity < 4 {
        let grown = receiver
            .grow_stopped_inner(
                Some(&domain.lease),
                Box::new(roots),
                B5Growth {
                    young_capacity: desc.young_capacity.max(512),
                    old_capacity: desc.old_capacity.max(16),
                    cold_capacity: desc.cold_capacity.max(4),
                },
                RelocationFaultSelector::default(),
            )
            .unwrap_or_else(|failure| panic!("receiver reserve: {:?}", failure.rejection));
        receiver = grown.owner;
        roots = [grown.roots[0]];
    }

    let initial_generation = receiver.owner_identity().unwrap().0;
    let mut expected_identity = receiver.owner_identity().unwrap();
    let initial_base = owner_projection_state(&receiver).base_address;
    let expected_vheap_words = bytes.len() / BEAM_WORD_BYTES;

    for iteration in 0..16_usize {
        let place_in_fragment = iteration % 2 == 0;
        let allocation = Some(RegionSetIncomingMessageAllocation::new(
            if place_in_fragment { 0 } else { 64 },
        ));
        let mut reserved_fragment_slots = 0_usize;
        let mut retained = Some(vec![owned_single.clone()]);
        let commit = receiver
            .try_install_same_vm_incoming_message_batch_with_fragment_slot(
                &domain.lease,
                &mut retained,
                |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                allocation,
                base,
                || {
                    reserved_fragment_slots += 1;
                    Ok(())
                },
            )
            .unwrap()
            .unwrap()
            .expect("the 64 KiB leased binary message fits the receiver tail");
        assert!(retained.is_none());
        assert!(commit.rewritten_existing_roots.is_none());
        assert_eq!(receiver.owner_identity().unwrap(), expected_identity);
        assert_eq!(owner_projection_state(&receiver).base_address, initial_base);
        assert_eq!(
            reserved_fragment_slots,
            usize::from(place_in_fragment),
            "only fragment-placed binary messages reserve a matched fragment slot"
        );
        assert_eq!(commit.report.placed_in_fragment, place_in_fragment);
        assert_eq!(commit.fragment_span.is_some(), place_in_fragment);
        assert_eq!(commit.report.imported_young_binary_leases, 1);
        assert_eq!(
            commit.report.imported_young_binary_words,
            expected_vheap_words
        );
        assert_eq!(
            commit.report.replacement_young_binary_words,
            expected_vheap_words
        );

        let message_root = commit.exported_roots[0];
        let live = LiveB5Source::open(&receiver).unwrap();
        assert_eq!(
            live.descriptor.cold_len, 1,
            "vacant cold slot reuse keeps cold_len flat across repeated Minor collections"
        );
        let DecodedExecutionWord::Direct(reference) = message_root.decode().unwrap() else {
            panic!("the imported binary message is a direct window");
        };
        let (space, index, _) = live
            .direct_coordinate(reference, RelocationWordLocation::Root(0))
            .unwrap();
        let ObjectStorageControl::Header(header) =
            live.word(space, index).unwrap().decode_control().unwrap()
        else {
            panic!("the imported binary starts with an object header");
        };
        let window = live.validate_binary_window(space, index, header).unwrap();
        let lease = window.lease.expect("64 KiB binary uses a cold lease");
        assert_eq!(lease.slot_index, 0);
        assert_eq!(
            lease.slot_generation,
            DescriptorSlotGeneration::for_test(
                core::num::NonZeroU64::new(iteration as u64 + 1).unwrap()
            )
        );
        let (slot, _, _) = live.record_pointer(0).unwrap();
        assert_eq!(
            slot.placement,
            if place_in_fragment {
                HeapObjectPlacement::Fragment
            } else {
                HeapObjectPlacement::Heap
            }
        );

        assert_eq!(
            receiver
                .with_owner_term_ref(message_root, |term| term.as_binary_bytes().unwrap())
                .unwrap(),
            Some(bytes.clone())
        );
        assert_heap_stock_matches_census(&receiver);
        receiver
            .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Minor, &mut roots)
            .unwrap();
        let after_minor = receiver.owner_identity().unwrap();
        assert_eq!(after_minor.0, initial_generation);
        assert_eq!(owner_projection_state(&receiver).base_address, initial_base);
        expected_identity = after_minor;
        assert_heap_stock_matches_census(&receiver);
    }

    // Overflow refusal on incoming message batch preserves both caller OwnedTerm and receiver.
    let before_overflow = owner_projection_state(&receiver);
    let overflow_base = RegionSetFragmentInstallVHeapBase {
        young_binary_words: usize::MAX,
        old_binary_words: 0,
    };
    let mut retained = Some(vec![owned_single]);
    let refusal = receiver
        .try_install_same_vm_incoming_message_batch(
            &domain.lease,
            &mut retained,
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            Some(RegionSetIncomingMessageAllocation::new(64)),
            overflow_base,
        )
        .unwrap()
        .unwrap_err();
    assert_eq!(
        refusal.rejection,
        RegionSetFragmentInstallRejection::YoungBinaryVHeapAccountingOverflow
    );
    assert!(retained.is_some());
    assert_eq!(owner_projection_state(&receiver), before_overflow);

    // Overflow refusal on ExportSelectedRoots multi-fragment copy also preserves receiver.
    let overflow_transit = receiver
        .prepare_fragment_heap_copy_transit(&domain.lease, make_shared_fragment(&mut sender))
        .unwrap();
    let multi_refusal = match receiver.install_multi_fragment_copy_with_output(
        &domain.lease,
        Box::new(roots),
        vec![overflow_transit],
        MultiFragmentOutputPlan::ExportSelectedRoots {
            expected: 1,
            incoming_message_copy: None,
        },
        overflow_base,
        &OwnedTermImportBatchFaultSelector::default(),
    ) {
        Err(failure) => failure,
        Ok(_) => panic!("overflowing base must reject before mutating the receiver"),
    };
    assert_eq!(
        multi_refusal.rejection,
        FragmentHeapCopyRejection::YoungBinaryVHeapAccountingOverflow
    );
    receiver = multi_refusal.owner;
    assert_eq!(owner_projection_state(&receiver), before_overflow);

    // Fitting ExportSelectedRoots multi-fragment copy with two slices sharing one carrier
    // initializes the carrier once, reuses cold slot 0, and preserves receiver identity.
    let shared_transit = receiver
        .prepare_fragment_heap_copy_transit(&domain.lease, make_shared_fragment(&mut sender))
        .unwrap();
    let multi = receiver
        .install_multi_fragment_copy_with_output(
            &domain.lease,
            Box::new(roots),
            vec![shared_transit],
            MultiFragmentOutputPlan::ExportSelectedRoots {
                expected: 1,
                incoming_message_copy: None,
            },
            base,
            &OwnedTermImportBatchFaultSelector::default(),
        )
        .unwrap_or_else(|failure| panic!("shared ExportSelectedRoots: {:?}", failure.rejection));
    receiver = multi.owner;
    assert_eq!(receiver.owner_identity().unwrap(), expected_identity);
    assert_eq!(owner_projection_state(&receiver).base_address, initial_base);
    assert_eq!(multi.existing_roots.as_ref(), &roots);
    assert_eq!(multi.imported_binary_vheap.young_leases, 1);
    assert_eq!(
        multi.imported_binary_vheap.young_words,
        expected_vheap_words
    );
    assert_eq!(multi.replacement_young_binary_words, expected_vheap_words);
    assert_eq!(
        LiveB5Source::open(&receiver).unwrap().descriptor.cold_len,
        1
    );
    let pair_root = multi.exported_roots[0];
    receiver
        .with_owner_term_ref(pair_root, |term| {
            assert_eq!(term.tuple_arity().unwrap(), Some(2));
            term.with_tuple_element(0, |left| {
                assert_eq!(
                    left.as_binary_bytes().unwrap().as_deref(),
                    Some(&bytes[..16_384])
                );
            })
            .unwrap()
            .unwrap();
            term.with_tuple_element(1, |right| {
                assert_eq!(
                    right.as_binary_bytes().unwrap().as_deref(),
                    Some(&bytes[16_384..])
                );
            })
            .unwrap()
            .unwrap();
        })
        .unwrap();
    assert_heap_stock_matches_census(&receiver);
    receiver.close();
    sender.close();
}
