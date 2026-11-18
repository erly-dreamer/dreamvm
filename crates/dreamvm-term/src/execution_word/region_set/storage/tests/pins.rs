//! Pinned term and root custody tests.

use super::*;

#[test]
fn scoped_binary_projection_preserves_leased_windows_and_inline_bounds() {
    let domain = Domain::new();
    let payload: Arc<[u8]> = Arc::from((0_u8..67).collect::<Vec<_>>());
    let inline_one = [0xa5_u8];
    let inline_many = (0_u8..64).collect::<Vec<_>>();
    let inline_many_words = inline_many
        .as_chunks::<8>()
        .0
        .iter()
        .map(|&chunk| u64::from_be_bytes(chunk))
        .collect::<Vec<_>>();
    let mut young = FreshDirectInput::empty();
    let leased_index = append_direct_object(
        &mut young,
        leased_binary_words(
            ObjectKind::Binary,
            8,
            520,
            1,
            DescriptorSlotGeneration::INITIAL,
        ),
    );
    let unaligned_index = append_direct_object(
        &mut young,
        leased_binary_words(
            ObjectKind::Binary,
            1,
            520,
            1,
            DescriptorSlotGeneration::INITIAL,
        ),
    );
    let empty_index =
        append_direct_object(&mut young, inline_binary_words(ObjectKind::Binary, 0, &[]));
    let one_index = append_direct_object(
        &mut young,
        inline_binary_words(
            ObjectKind::Binary,
            8,
            &[u64::from_be_bytes([inline_one[0], 0, 0, 0, 0, 0, 0, 0])],
        ),
    );
    let many_index = append_direct_object(
        &mut young,
        inline_binary_words(ObjectKind::Binary, 512, &inline_many_words),
    );
    let partial_index = append_direct_object(
        &mut young,
        inline_binary_words(ObjectKind::BitBinary, 9, &[0xff80_0000_0000_0000]),
    );
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young,
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(binary_lease(
                    BinaryLeaseGeneration::Young,
                    Arc::clone(&payload),
                )),
                Some(ResidentDescriptorInput::MatchContext(
                    ResidentMatchContextDescriptor::new(nil_word(), 3, 519).unwrap(),
                )),
                Some(ResidentDescriptorInput::MatchContext(
                    ResidentMatchContextDescriptor::new(nil_word(), 8, 520).unwrap(),
                )),
            ]
            .into_boxed_slice(),
            descriptor_capacity: 3,
        },
    )
    .unwrap();
    let root = |index| {
        owner
            .direct_execution_word_for_test(DirectSpace::Young, index, DirectKind::Boxed)
            .unwrap()
    };
    let leased = root(leased_index);
    let unaligned = root(unaligned_index);
    let empty = root(empty_index);
    let one = root(one_index);
    let many = root(many_index);
    let partial = root(partial_index);
    let match_context = external_word(2);
    let aligned_match_context = external_word(3);
    owner
        .overwrite_descriptor_child_for_test(NonZeroU32::new(2).unwrap(), 0, leased)
        .unwrap();
    owner
        .overwrite_descriptor_child_for_test(NonZeroU32::new(3).unwrap(), 0, leased)
        .unwrap();
    let callbacks = Cell::new(0_usize);

    for (word, expected) in [
        (leased, 67),
        (unaligned, 67),
        (empty, 0),
        (one, 1),
        (many, 64),
        (partial, 1),
        (match_context, 67),
    ] {
        owner
            .with_owner_term_ref(word, |bitstring| {
                assert_eq!(
                    bitstring.bitstring_referenced_byte_size().unwrap(),
                    Some(expected)
                );
            })
            .unwrap();
    }

    for (word, expected) in [(leased, 520), (partial, 9), (match_context, 516)] {
        owner
            .with_owner_term_ref(word, |bitstring| {
                assert_eq!(bitstring.bitstring_bit_len().unwrap(), Some(expected));
            })
            .unwrap();
    }

    owner
        .with_owner_term_ref(leased, |binary| {
            let observed = binary
                .with_binary_bytes(|bytes| {
                    callbacks.set(callbacks.get() + 1);
                    assert_eq!(bytes, &payload[1..66]);
                    assert_eq!(bytes.as_ptr(), payload[1..66].as_ptr());
                    bytes.len()
                })
                .unwrap();
            assert_eq!(observed, Some(65));
            let window = binary
                .with_binary_window(2, 5, |bytes| {
                    callbacks.set(callbacks.get() + 1);
                    assert_eq!(bytes, &payload[3..8]);
                    assert_eq!(bytes.as_ptr(), payload[3..8].as_ptr());
                })
                .unwrap();
            assert_eq!(window, Some(()));
            let zero = binary
                .with_binary_window(65, 0, |bytes| {
                    callbacks.set(callbacks.get() + 1);
                    assert!(bytes.is_empty());
                })
                .unwrap();
            assert_eq!(zero, Some(()));
            assert_eq!(
                binary.as_binary_bytes().unwrap(),
                Some(payload[1..66].to_vec())
            );

            let before = callbacks.get();
            assert_eq!(
                binary
                    .with_binary_window(64, 2, |_| callbacks.set(callbacks.get() + 1))
                    .unwrap(),
                None
            );
            assert_eq!(
                binary
                    .with_binary_window(usize::MAX, 1, |_| callbacks.set(callbacks.get() + 1))
                    .unwrap(),
                None
            );
            assert_eq!(callbacks.get(), before);

            let mut copied = [0_u8; 5];
            assert!(binary.copy_binary_window(2, &mut copied).unwrap());
            assert_eq!(copied, payload[3..8]);
            let mut unchanged = [0xa5_u8; 2];
            assert!(!binary.copy_binary_window(64, &mut unchanged).unwrap());
            assert_eq!(unchanged, [0xa5; 2]);
        })
        .unwrap();

    owner
        .with_owner_term_ref(unaligned, |binary| {
            let bytes = binary.copy_aligned_bitstring_bytes().unwrap().unwrap();
            assert_eq!(bytes.len(), 65);
            assert_eq!(&bytes[..3], &[0, 2, 4]);
            assert_eq!(
                binary
                    .with_binary_window(1, 2, |bytes| bytes.to_vec())
                    .unwrap(),
                Some(vec![2, 4])
            );
        })
        .unwrap();

    owner
        .with_owner_term_ref(aligned_match_context, |binary| {
            assert_eq!(binary.bitstring_bit_len().unwrap(), Some(512));
            assert_eq!(
                binary.as_binary_bytes().unwrap(),
                Some(payload[2..66].to_vec())
            );
            assert_eq!(
                binary
                    .with_binary_window(1, 2, |bytes| bytes.to_vec())
                    .unwrap(),
                Some(payload[3..5].to_vec())
            );
        })
        .unwrap();

    // Both actual normalization paths refuse before the visitor. The source
    // word, descriptor cursor and complete bytes remain readable after refusal.
    for (word, expected) in [
        (unaligned, vec![2, 4]),
        (aligned_match_context, payload[3..5].to_vec()),
    ] {
        owner
            .with_owner_term_ref(word, |binary| {
                let source = binary.prepare_binary_match_source().unwrap().unwrap();
                let before = (source.bit_position(), source.bit_end());
                let bytes_before = binary.copy_aligned_bitstring_bytes().unwrap().unwrap();
                let callbacks = Cell::new(0_usize);
                let (rejected, hits) =
                    crate::with_binary_window_normalization_allocation_failure(|| {
                        binary.with_binary_window(1, 2, |_| callbacks.set(callbacks.get() + 1))
                    });
                assert!(matches!(
                    rejected,
                    Err(RegionSetTermProjectionRejection::Allocation)
                ));
                assert_eq!((hits, callbacks.get()), (1, 0));
                let source = binary.prepare_binary_match_source().unwrap().unwrap();
                assert_eq!((source.bit_position(), source.bit_end()), before);
                assert_eq!(
                    binary.copy_aligned_bitstring_bytes().unwrap().unwrap(),
                    bytes_before
                );
                assert_eq!(
                    binary
                        .with_binary_window(1, 2, |bytes| {
                            callbacks.set(callbacks.get() + 1);
                            bytes.to_vec()
                        })
                        .unwrap(),
                    Some(expected)
                );
                assert_eq!(callbacks.get(), 1);
            })
            .unwrap();
    }

    for (word, expected) in [
        (empty, Vec::new()),
        (one, inline_one.to_vec()),
        (many, inline_many.clone()),
    ] {
        owner
            .with_owner_term_ref(word, |binary| {
                assert_eq!(
                    binary
                        .with_binary_bytes(|bytes| {
                            callbacks.set(callbacks.get() + 1);
                            bytes.to_vec()
                        })
                        .unwrap(),
                    Some(expected.clone())
                );
                assert_eq!(binary.as_binary_bytes().unwrap(), Some(expected));
            })
            .unwrap();
    }

    for word in [partial, nil_word(), external_word(2)] {
        owner
            .with_owner_term_ref(word, |not_binary| {
                let before = callbacks.get();
                assert_eq!(
                    not_binary
                        .with_binary_bytes(|_| callbacks.set(callbacks.get() + 1))
                        .unwrap(),
                    None
                );
                assert_eq!(callbacks.get(), before);
            })
            .unwrap();
    }

    owner
        .with_owner_term_ref_pair(leased, many, |leased, inline| {
            let paired = leased
                .with_binary_window(0, 64, |leased_bytes| {
                    inline.with_binary_window(0, 64, |inline_bytes| {
                        callbacks.set(callbacks.get() + 1);
                        assert_eq!(leased_bytes, &payload[1..65]);
                        assert_eq!(leased_bytes.as_ptr(), payload[1..65].as_ptr());
                        assert_eq!(inline_bytes, inline_many);
                    })
                })
                .unwrap()
                .expect("leased window");
            assert_eq!(paired.unwrap(), Some(()));
        })
        .unwrap();
    owner
        .with_owner_term_ref_pair(leased, leased, |left, right| {
            let same_root = left
                .with_binary_window(1, 4, |left_bytes| {
                    right.with_binary_window(2, 4, |right_bytes| {
                        assert_eq!(left_bytes, &payload[2..6]);
                        assert_eq!(right_bytes, &payload[3..7]);
                    })
                })
                .unwrap()
                .expect("left same-root window");
            assert_eq!(same_root.unwrap(), Some(()));
        })
        .unwrap();

    owner
        .overwrite_direct_execution_for_test(
            DirectSpace::Young,
            leased_index + 1,
            ExecutionWord::small(7).unwrap(),
        )
        .unwrap();
    let malformed = RegionSetTermRef {
        owner: &owner,
        word: leased,
        source: None,
        _thread_bound: PhantomData,
    };
    let before = callbacks.get();
    assert!(matches!(
        malformed.with_binary_bytes(|_| callbacks.set(callbacks.get() + 1)),
        Err(RegionSetTermProjectionRejection::OwnerStorageMalformed)
    ));
    assert_eq!(callbacks.get(), before);
    let mut unchanged = [0xa5_u8; 3];
    assert!(matches!(
        malformed.copy_binary_window(0, &mut unchanged),
        Err(RegionSetTermProjectionRejection::OwnerStorageMalformed)
    ));
    assert_eq!(unchanged, [0xa5; 3]);
    owner
        .with_owner_term_ref(match_context, |malformed_context| {
            assert!(matches!(
                malformed_context.bitstring_bit_len(),
                Err(RegionSetTermProjectionRejection::OwnerStorageMalformed)
            ));
        })
        .unwrap();
    owner.close();
}

#[test]
fn term_build_recipe_transfer_preserves_storage_and_qualified_root_roles() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let root = external_word(1);
    let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
        let retained = builder.existing(roots.get(0).unwrap())?;
        let small = builder.small(7)?;
        let tuple = builder.tuple(&[retained, retained, small])?;
        builder.select_result(tuple)
    })
    .unwrap();
    let values = semantic_graph(&plan).values.as_ptr() as usize;
    let nodes = semantic_graph(&plan).nodes.as_ptr() as usize;
    let transfer = plan.into_transfer();
    let transfer = std::thread::spawn(move || {
        let plan = transfer.restore();
        assert_eq!(semantic_graph(&plan).values.as_ptr() as usize, values);
        assert_eq!(semantic_graph(&plan).nodes.as_ptr() as usize, nodes);
        plan.into_transfer()
    })
    .join()
    .unwrap();
    let prepared = transfer
        .restore()
        .prepare_same_vm_process_term_build(
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([0])).unwrap(),
        )
        .unwrap();
    let commit = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([root]),
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 0,
                old_binary_words: 0,
            },
            prepared,
        )
        .unwrap();
    owner
        .with_owner_term_ref(commit.exported_root, |tuple| {
            tuple
                .with_tuple_element(0, |left| {
                    tuple
                        .with_tuple_element(1, |right| {
                            assert!(left.exact_equal(&right).unwrap());
                        })
                        .unwrap()
                        .unwrap();
                })
                .unwrap()
                .unwrap();
            tuple
                .with_tuple_element(2, |small| assert_eq!(small.as_small(), Some(7)))
                .unwrap()
                .unwrap();
        })
        .unwrap();
    owner.close();
}

fn assert_hash_root_role(workspace: &PreparedLexicalSemanticWorkspace, role: usize) {
    assert!(matches!(
        workspace.hash_tasks.last(),
        Some(OtpHashTask::RootValue(OtpHashValueLocation::Source(
            PreparedLexicalSemanticValueLocus::RootedRole(actual)
        ))) if *actual == role
    ));
}

#[test]
fn semantic_workspace_transfer_preserves_selection_and_foreign_refusal() {
    let domain = Domain::new();
    let owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let sibling = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let operation_qualification = ModuleLiteralSourceQualification::new();
    let mut operation_only = PreparedLexicalSemanticWorkspace::new();
    operation_only.operation = Some(PreparedLexicalSemanticOperation {
        identity: owner.root_scan_identity(&domain.lease).unwrap(),
        qualification: PreparedLexicalSemanticQualification::Activated(Arc::clone(
            &operation_qualification,
        )),
        purpose: PreparedLexicalSemanticPurpose::ExactHash,
    });
    operation_only
        .hash_tasks
        .push(OtpHashTask::RootValue(OtpHashValueLocation::Source(
            PreparedLexicalSemanticValueLocus::RootedRole(991),
        )));
    let (rejection, operation_only) =
        match withdraw_semantic_workspace(operation_only, &sibling, &domain.lease) {
            Err(failure) => failure,
            Ok(_) => panic!("operation publication must qualify without a selection"),
        };
    assert!(matches!(
        rejection,
        RegionSetSemanticWorkspaceTransferRejection::Root(
            RegionRootValidationRejection::OwnerGenerationMismatch { .. }
        )
    ));
    assert_hash_root_role(&operation_only, 991);
    let operation_transfer = withdraw_semantic_workspace(operation_only, &owner, &domain.lease)
        .unwrap_or_else(|(rejection, _)| panic!("operation transfer retry: {rejection:?}"));
    let (rejection, operation_transfer) =
        match rejoin_semantic_workspace(operation_transfer, &sibling, &domain.lease) {
            Err(failure) => failure,
            Ok(_) => panic!("operation publication must rejoin its original heap"),
        };
    assert!(matches!(
        rejection,
        RegionSetSemanticWorkspaceTransferRejection::Root(
            RegionRootValidationRejection::OwnerGenerationMismatch { .. }
        )
    ));
    let operation_only = rejoin_semantic_workspace(operation_transfer, &owner, &domain.lease)
        .unwrap_or_else(|(rejection, _)| panic!("operation restore retry: {rejection:?}"));
    assert_hash_root_role(&operation_only, 991);
    assert!(operation_only.get_map_elements.is_none());
    let PreparedLexicalSemanticQualification::Activated(actual_qualification) =
        &operation_only.operation.as_ref().unwrap().qualification
    else {
        panic!("the original activated qualification survives owner transfer");
    };
    assert!(Arc::ptr_eq(actual_qualification, &operation_qualification));
    drop(operation_only);
    let word = external_word(1);
    let pin = owner
        .with_owner_term_ref(word, |value| value.pin().unwrap())
        .unwrap();
    let qualification = ModuleLiteralSourceQualification::new();
    let mut workspace = PreparedLexicalSemanticWorkspace::new();
    workspace.instruction_barrier = Some((19, PreparedLexicalSemanticPurpose::GetMapElements));
    workspace
        .hash_tasks
        .push(OtpHashTask::RootValue(OtpHashValueLocation::Source(
            PreparedLexicalSemanticValueLocus::RootedRole(71),
        )));
    workspace.get_map_elements = Some(PreparedGetMapElementsSelectionState {
        expected: 2,
        identity: Some(owner.root_scan_identity(&domain.lease).unwrap()),
        qualification: Some(Arc::clone(&qualification)),
        matches: Default::default(),
        values: vec![PreparedGetMapElementsValueSelection::Resident(pin)],
    });
    let forward = workspace
        .prepare_owner_transfer_storage(&owner, &domain.lease)
        .unwrap();
    let inverse = workspace
        .prepare_owner_rollback_storage(&owner, &domain.lease)
        .unwrap();
    let inverse_values = inverse.0.as_ptr();
    let transfer = workspace.into_prepared_owner_transfer(forward);
    let (rejection, transfer) = match rejoin_semantic_workspace(transfer, &sibling, &domain.lease) {
        Err(failure) => failure,
        Ok(_) => panic!("foreign owner cannot restore semantic custody"),
    };
    assert!(matches!(
        rejection,
        RegionSetSemanticWorkspaceTransferRejection::Root(
            RegionRootValidationRejection::OwnerGenerationMismatch { .. }
        )
    ));
    // Destination refusal leaves source-local inverse storage untouched.
    transfer
        .validate_owner_restore(&owner, &domain.lease)
        .unwrap();
    let workspace = transfer.into_prepared_owner_restore(inverse);
    assert_eq!(
        workspace.get_map_elements.as_ref().unwrap().values.as_ptr(),
        inverse_values
    );
    assert_hash_root_role(&workspace, 71);
    let transfer = withdraw_semantic_workspace(workspace, &owner, &domain.lease)
        .unwrap_or_else(|(rejection, _)| panic!("semantic transfer after rollback: {rejection:?}"));
    sibling.close();
    let lease = domain.owner.acquire_scheduler_lease().unwrap();
    let owner = std::thread::spawn(move || {
        let workspace = rejoin_semantic_workspace(transfer, &owner, &lease)
            .unwrap_or_else(|(rejection, _)| panic!("semantic restore: {rejection:?}"));
        assert_eq!(
            workspace.instruction_barrier,
            Some((19, PreparedLexicalSemanticPurpose::GetMapElements))
        );
        assert_hash_root_role(&workspace, 71);
        let selection = workspace.get_map_elements.unwrap();
        assert_eq!(selection.expected, 2);
        assert!(Arc::ptr_eq(
            selection.qualification.as_ref().unwrap(),
            &qualification
        ));
        assert_eq!(selection.values.len(), 1);
        let PreparedGetMapElementsValueSelection::Resident(pin) = &selection.values[0] else {
            panic!("original selected pin must survive");
        };
        owner
            .with_owner_pinned_term_ref_pair(pin, word, |left, right| {
                assert!(left.exact_equal(&right).unwrap());
            })
            .unwrap();
        drop(selection);
        owner
    })
    .join()
    .unwrap();
    owner.close();
}

#[test]
fn pinned_term_borrowed_custody_refuses_foreign_owner_and_preserves_source_inverse() {
    let domain = Domain::new();
    let owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let sibling = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let word = external_word(1);
    let pin = owner
        .with_owner_term_ref(word, |value| value.pin().unwrap())
        .unwrap();
    assert!(
        sibling
            .prepare_pinned_term_owner_transfer_storage(&domain.lease, &pin)
            .is_err()
    );
    let (forward, inverse) = owner
        .prepare_pinned_term_owner_transfer_storage(&domain.lease, &pin)
        .unwrap();
    let flight = pin.into_prepared_owner_transfer(forward);
    assert!(
        sibling
            .prepare_pinned_term_owner_restore_storage(&domain.lease, &flight)
            .is_err()
    );
    owner
        .validate_pinned_term_owner_restore(&domain.lease, &flight)
        .unwrap();
    let pin = flight.into_prepared_owner_restore(inverse);
    owner
        .with_owner_pinned_term_ref_pair(&pin, word, |left, right| {
            assert!(left.exact_equal(&right).unwrap())
        })
        .unwrap();
    drop(pin);
    sibling.close();
    owner.close();
}

#[test]
fn pinned_term_owner_transfer_moves_with_the_same_heap() {
    let domain = Domain::new();
    let owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let word = external_word(1);
    let pin = owner
        .with_owner_term_ref(word, |value| value.pin().unwrap())
        .unwrap();
    let transfer = owner
        .prepare_pinned_term_owner_transfer(&domain.lease, pin)
        .unwrap_or_else(|(rejection, _)| panic!("pin transfer: {rejection:?}"));
    let before = owner.owner_identity().unwrap();
    let lease = domain.owner.acquire_scheduler_lease().unwrap();
    let owner = std::thread::spawn(move || {
        let pin = owner
            .restore_pinned_term_owner_transfer(&lease, transfer)
            .unwrap_or_else(|(rejection, _)| panic!("pin restore: {rejection:?}"));
        assert_eq!(owner.owner_identity().unwrap(), before);
        owner
            .with_owner_pinned_term_ref_pair(&pin, word, |left, right| {
                assert!(left.exact_equal(&right).unwrap());
            })
            .unwrap();
        drop(pin);
        owner
    })
    .join()
    .unwrap();
    assert_eq!(owner.owner_identity().unwrap(), before);
    owner.close();
}

#[test]
fn pinned_term_owner_transfer_refuses_other_heaps_and_preserves_sources() {
    let domain = Domain::new();
    let foreign_domain = Domain::new();
    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let sibling = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let pin = owner
        .with_owner_term_ref(nil_word(), |value| value.pin().unwrap())
        .unwrap();
    let (rejection, pin) =
        match owner.prepare_pinned_term_owner_transfer(&foreign_domain.lease, pin) {
            Err(failure) => failure,
            Ok(_) => panic!("a foreign lease cannot detach a pin"),
        };
    assert!(matches!(
        rejection,
        RegionSetPinnedTermTransferRejection::TermDomain(TermDomainClockRejection::DomainMismatch)
    ));
    let transfer = owner
        .prepare_pinned_term_owner_transfer(&domain.lease, pin)
        .unwrap_or_else(|(rejection, _)| panic!("source retry: {rejection:?}"));
    let (rejection, transfer) =
        match sibling.restore_pinned_term_owner_transfer(&domain.lease, transfer) {
            Err(failure) => failure,
            Ok(_) => panic!("an immediate word cannot disguise a different heap"),
        };
    assert!(matches!(
        rejection,
        RegionSetPinnedTermTransferRejection::Pin(RegionSetPinnedTermBatchRejection::Pin {
            rejection: RegionSetPinnedTermRejection::OwnerGenerationMismatch,
            ..
        })
    ));
    let pin = owner
        .restore_pinned_term_owner_transfer(&domain.lease, transfer)
        .unwrap_or_else(|(rejection, _)| panic!("original owner retry: {rejection:?}"));
    owner
        .with_owner_pinned_term_ref_pair(&pin, nil_word(), |left, right| {
            assert!(left.exact_equal(&right).unwrap());
        })
        .unwrap();
    drop(pin);
    sibling.close();
    owner.close();
}

#[test]
fn transaction_local_pins_reject_foreign_and_faulted_scratch_without_mutation() {
    let domain = Domain::new();
    let foreign_domain = Domain::new();
    let owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let foreign = RegionSetOwner::build_empty(&foreign_domain.lease).unwrap();
    let foreign_pin = foreign
        .with_owner_term_ref(ExecutionWord::nil(), |value| value.pin().unwrap())
        .unwrap();
    let identity = owner.root_scan_identity(&domain.lease).unwrap();
    let before = owner_projection_state(&owner);
    assert!(matches!(
        owner
            .combine_complete_roots_and_pins(&identity, 0, core::iter::empty(), vec![foreign_pin],),
        Err(RegionSetPinnedTermBatchRejection::Pin {
            rejection: RegionSetPinnedTermRejection::ForeignDomain,
            ..
        })
    ));
    assert_eq!(owner_projection_state(&owner), before);

    let local_pin = owner
        .with_owner_term_ref(ExecutionWord::nil(), |value| value.pin().unwrap())
        .unwrap();
    arm_exact_box_overcapacity_fault();
    assert!(matches!(
        owner.combine_complete_roots_and_pins(&identity, 0, core::iter::empty(), vec![local_pin],),
        Err(RegionSetPinnedTermBatchRejection::Allocation)
    ));
    assert_eq!(owner_projection_state(&owner), before);
    foreign.close();
    owner.close();
}

#[test]
fn single_transaction_pin_preserves_validation_and_exact_scratch_contract() {
    let domain = Domain::new();
    let foreign_domain = Domain::new();
    let owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let foreign = RegionSetOwner::build_empty(&foreign_domain.lease).unwrap();
    let identity = owner.root_scan_identity(&domain.lease).unwrap();
    let before = owner_projection_state(&owner);
    let foreign_pin = foreign
        .with_owner_term_ref(nil_word(), |value| value.pin().unwrap())
        .unwrap();
    arm_exact_box_overcapacity_fault();
    assert!(matches!(
        owner.combine_complete_roots_and_pin(&identity, 0, core::iter::empty(), foreign_pin),
        Err(RegionSetPinnedTermBatchRejection::Pin {
            rejection: RegionSetPinnedTermRejection::ForeignDomain,
            ..
        })
    ));
    // The foreign refusal must leave the allocation fault armed.
    let pin = owner
        .with_owner_term_ref(nil_word(), |value| value.pin().unwrap())
        .unwrap();
    assert!(matches!(
        owner.combine_complete_roots_and_pin(&identity, 0, core::iter::empty(), pin),
        Err(RegionSetPinnedTermBatchRejection::Allocation)
    ));
    assert_eq!(owner_projection_state(&owner), before);
    let pin = owner
        .with_owner_term_ref(nil_word(), |value| value.pin().unwrap())
        .unwrap();
    assert!(matches!(
        owner.combine_complete_roots_and_pin(&identity, 1, core::iter::empty(), pin),
        Err(
            RegionSetPinnedTermBatchRejection::CompleteRootCountMismatch {
                expected: 1,
                observed: 0
            }
        )
    ));
    let pin = owner
        .with_owner_term_ref(nil_word(), |value| value.pin().unwrap())
        .unwrap();
    let combined = owner
        .combine_complete_roots_and_pin(&identity, 1, [nil_word()].into_iter(), pin)
        .unwrap();
    assert_eq!(&*combined, &[nil_word(), nil_word()]);
    assert_eq!(owner_projection_state(&owner), before);
    foreign.close();
    owner.close();
}

#[test]
fn unused_transaction_pin_does_not_change_binary_vheap_accounting() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let existing = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let pin = owner
        .with_owner_term_ref(existing, |value| value.pin().unwrap())
        .unwrap();
    let identity = owner.root_scan_identity(&domain.lease).unwrap();
    let combined = owner
        .combine_complete_roots_and_pins(&identity, 1, [existing].into_iter(), vec![pin])
        .unwrap();
    let plan = PreparedTermBuildPlan::build(1, |builder, _roots| {
        let result = builder.small(11)?;
        builder.select_result(result)
    })
    .unwrap()
    .prepare_same_vm_process_term_build_with_transient_pins(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        1,
        1,
    )
    .unwrap();
    let commit = owner
        .install_prepared_term_build(
            &domain.lease,
            combined,
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 101,
                old_binary_words: 103,
            },
            plan,
        )
        .unwrap();
    assert!(commit.rewritten_existing_roots.is_none());
    assert_eq!(commit.replacement_young_binary_words, 101);
    assert_eq!(commit.replacement_old_binary_words, 103);
    assert_eq!(
        commit.exported_root.decode().unwrap(),
        DecodedExecutionWord::Small(11)
    );
    owner.close();
}

#[test]
fn transaction_pin_source_exposes_no_word_or_owner_projection() {
    let source = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/execution_word/region_set/storage.rs"
    ));
    let pin_clone = ["impl Clone for RegionSet", "PinnedTerm"].concat();
    let pin = source
        .split("pub struct RegionSetPinnedTerm")
        .nth(1)
        .and_then(|tail| tail.split("}\n").next())
        .expect("the RegionSet pin declaration remains present");
    assert!(!pin.contains("pub word"));
    assert!(!pin.contains("pub owner"));
    assert!(!source.contains(&pin_clone));
}
