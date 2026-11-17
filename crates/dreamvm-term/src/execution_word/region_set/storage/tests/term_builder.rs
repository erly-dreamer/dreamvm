//! Term builder tests.

use super::*;
use crate::execution_word::region_set::storage::young_cursor::persistent::message::MessageMeasure;

fn literal_area_binding_slot(
    owner: &RegionSetOwner,
    root: ExecutionWord,
    expected: &ResidentLiteralArea,
) -> u32 {
    let source = LiveB5Source::open_region_set_detach(owner).unwrap();
    let DecodedExecutionWord::External(reference) = root.decode().unwrap() else {
        panic!("a published literal root uses its checked area binding");
    };
    let (_, area) = source
        .literal_area_binding(reference, RelocationWordLocation::Root(0))
        .unwrap();
    assert!(area.same_source(expected));
    let coordinate = area
        .resolve_external_root(reference)
        .expect("the process word names an exact public area object");
    assert!(area.contains_public_root(coordinate));
    reference.owner_slot()
}

#[test]
fn checked_plan_heap_words_include_aliased_boxes_and_reject_partial_families() {
    let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
        let mut tail = builder.existing(roots.get(0).unwrap())?;
        let head = builder.bigint(NumBigInt::from(1_u8) << 80_usize)?;
        tail = builder.cons(head, tail)?;
        tail = builder.cons(head, tail)?;
        builder.select_result(tail)
    })
    .unwrap();
    assert_eq!(plan.complete_heap_words(), Some(3 + 2 + 2));
    let scalar = PreparedTermBuildPlan::build(0, |builder, _| {
        let value = builder.small(7)?;
        builder.select_result(value)
    })
    .unwrap();
    assert_eq!(scalar.complete_heap_words(), Some(0));
    let partial = PreparedTermBuildPlan::build(0, |builder, _| {
        let value = builder.float(7.0)?;
        builder.select_result(value)
    })
    .unwrap();
    // A boxed float occupies a header and one double (two heap words), but the
    // plan still refuses to authorize capacity for the family as complete.
    assert_eq!(partial.complete_heap_words(), None);
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let resolved = partial
        .prepare_same_vm_process_term_build_with_transient_pins(
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            0,
            0,
        )
        .unwrap();
    let built = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            resolved,
        )
        .unwrap();
    assert_eq!(built.allocation_words, 2);
    owner.close();
}

#[test]
fn canonical_integer_build_reports_boxed_heap_words() {
    let domain = Domain::new();
    let two_to_59 = NumBigInt::from(1_u64) << 59_usize;
    let two_to_64 = NumBigInt::from(1_u64) << 64_usize;
    let two_to_80 = NumBigInt::from(1_u64) << 80_usize;
    // OTP big.h uses one header followed by normalized Eterm-sized digits.
    // Canonical Small normalization has no allocated integer object.
    for (value, expected_words) in [
        (NumBigInt::from(0), 0),
        (&two_to_59 - 1, 0),
        (-&two_to_59, 0),
        (two_to_59.clone(), 2),
        (-&two_to_59 - 1, 2),
        (two_to_64, 3),
        (two_to_80.clone(), 3),
        (-two_to_80, 3),
    ] {
        let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let integer = builder.bigint(value.clone())?;
            builder.select_result(integer)
        })
        .unwrap()
        .into_transfer()
        .restore()
        .prepare_same_vm_process_term_build_with_transient_pins(
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            0,
            0,
        )
        .unwrap()
        .into_owner_transfer()
        .restore();
        let commit = owner
            .install_prepared_term_build(
                &domain.lease,
                Box::new([]),
                RegionSetFragmentInstallVHeapBase::default(),
                plan,
            )
            .unwrap();
        assert_eq!(
            commit.constructed_words,
            if expected_words == 0 {
                0
            } else {
                expected_words + 1
            }
        );
        assert_eq!(
            owner_projection_state(&owner).descriptor.cold_len,
            0,
            "canonical integer object for {value} uses direct words without cold descriptors",
        );
        assert_eq!(
            commit.allocation_words, expected_words,
            "original semantic integer allocation for {value}",
        );
        owner.close();
    }
}

#[test]
fn prepared_mailbox_payload_ref_scan_excludes_token_and_accepts_binary() {
    let domain = Domain::new();
    let reference = domain.vm.mint_ref_words(&[41, 43, 47]).unwrap();
    let label_reference = domain.vm.mint_ref_words(&[53, 59, 61]).unwrap();
    for has_label in [false, true] {
        let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let reference = builder.reference(reference.clone())?;
            let binary = builder.binary(OwnedBinaryBytes::from_vec(vec![7; 8]))?;
            let payload = builder.tuple(&[reference, binary, reference])?;
            let aggregate = if has_label {
                let label = builder.reference(label_reference.clone())?;
                builder.tuple(&[payload, label])?
            } else {
                builder.tuple(&[payload])?
            };
            builder.select_result(aggregate)
        })
        .unwrap()
        .prepare_same_vm_process_term_build_with_transient_pins(
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            0,
            0,
        )
        .unwrap();
        let mut references = Vec::new();
        let commit = owner
            .install_prepared_tuple_payload_ref_term_build(
                &domain.lease,
                Box::new([]),
                RegionSetFragmentInstallVHeapBase::default(),
                plan,
                &mut |reference| references.push(reference),
                None,
            )
            .unwrap();
        assert_eq!(references, [[41, 43, 47]]);
        assert_eq!(commit.fragment_words, 0);
        assert!(commit.fragment_span.is_none());
        assert_eq!(
            owner
                .with_term_ref(&domain.lease, commit.exported_root, |term| term
                    .tuple_arity())
                .unwrap()
                .unwrap(),
            Some(1 + usize::from(has_label))
        );
        owner.close();
    }
}

#[test]
fn prepared_message_ref_scan_waits_for_fragment_seat_admission() {
    let domain = Domain::new();
    let reference = domain.vm.mint_ref_words(&[67, 71, 73]).unwrap();
    let mut owner = four_word_owner(&domain);
    let before = owner_projection_state(&owner);
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let reference = builder.reference(reference.clone())?;
        let payload = builder.tuple(&[reference, reference, reference])?;
        let label = builder.small(17)?;
        let aggregate = builder.tuple(&[payload, label])?;
        builder.select_result(aggregate)
    })
    .unwrap()
    .prepare_same_vm_process_term_build_with_transient_pins(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        0,
        0,
    )
    .unwrap()
    .with_incoming_message_allocation(None);
    let mut references = Vec::new();
    let mut reservations = 0;
    let rejected = owner.install_prepared_message_pair_term_build(
        &domain.lease,
        Box::new([]),
        RegionSetFragmentInstallVHeapBase::default(),
        plan,
        &mut || {
            reservations += 1;
            Err(RegionSetTermBuildRejection::Allocation)
        },
        Some(&mut |reference| references.push(reference)),
        None,
    );
    assert!(matches!(
        rejected,
        Err(RegionSetTermBuildRejection::Allocation)
    ));
    assert_eq!(reservations, 1);
    assert!(references.is_empty());
    assert_eq!(owner_projection_state(&owner), before);
    owner.close();
}

fn four_word_owner(domain: &Domain) -> RegionSetOwner {
    let mut young = FreshDirectInput::empty();
    young.capacity = 4;
    RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young,
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            descriptor_capacity: 0,
        },
    )
    .unwrap()
}

#[test]
fn incoming_fitting_tuple_keeps_message_placement() {
    for free_words in [None, Some(3), Some(4)] {
        let domain = Domain::new();
        let mut owner = four_word_owner(&domain);
        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let seven = builder.small(7)?;
            let tuple = builder.tuple(&[seven, seven])?;
            builder.select_result(tuple)
        })
        .unwrap()
        .prepare_same_vm_process_term_build_with_transient_pins(
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            0,
            0,
        )
        .unwrap()
        .with_incoming_message_allocation(free_words.map(RegionSetIncomingMessageAllocation::new));
        let commit = match owner.try_install_prepared_term_tail_build(
            &domain.lease,
            &[],
            plan,
            RegionSetFragmentInstallVHeapBase::default(),
        ) {
            Ok(Ok(commit)) => commit,
            _ => panic!("the incoming tuple fits the original tail"),
        };
        let is_fragment = free_words.is_none_or(|free| free <= 3);
        assert_eq!(commit.allocation_words, 3);
        assert_eq!(commit.fragment_words, if is_fragment { 3 } else { 0 });
        assert_eq!(commit.fragment_span.is_some(), is_fragment);
        assert_eq!(
            owner.live_header().unwrap().descriptor.young_fragment_words,
            if is_fragment { 3 } else { 0 }
        );
        assert_heap_stock_matches_census(&owner);
        owner.close();
    }
}

#[test]
fn incoming_fragment_receipt_uses_reused_cold_generation_through_collection() {
    let domain = Domain::new();
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: direct_input_with_capacity(2, 128, DirectStartShape::Cons),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![Some(cold_integer(1))].into_boxed_slice(),
            descriptor_capacity: 2,
        },
    )
    .unwrap();
    let retained = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Cons)
        .unwrap();
    let collected = owner
        .collect_stopped_for(
            &domain.lease,
            Box::new([retained]),
            B5CollectionMode::Minor,
            None,
        )
        .unwrap_or_else(|failure| panic!("vacate the garbage cold slot: {:?}", failure.rejection));
    let mut owner = collected.owner;
    let retained = collected.roots[0];
    let reused_generation = owner.live_header().unwrap().cold[0].generation;
    assert_ne!(reused_generation, DescriptorSlotGeneration::INITIAL);
    assert_eq!(owner.live_header().unwrap().free_cold_slots.len(), 1);

    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let value = builder.port(Port::external(erly_symbols::Port::new(
            Atom::known("cold-port@identity.test"),
            99,
            0,
        )))?;
        builder.select_result(value)
    })
    .unwrap()
    .prepare_same_vm_process_term_build_with_transient_pins(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        0,
        0,
    )
    .unwrap()
    .with_incoming_message_allocation(None);
    let commit = match owner.try_install_prepared_term_tail_build(
        &domain.lease,
        &[retained],
        plan,
        RegionSetFragmentInstallVHeapBase::default(),
    ) {
        Ok(Ok(commit)) => commit,
        Ok(Err(_)) => panic!("the incoming cold integer must fit the vacant cold slot"),
        Err((_, rejection)) => panic!("incoming Fragment tail refused: {rejection:?}"),
    };
    assert!(commit.rewritten_existing_roots.is_none());
    let retained = commit
        .rewritten_existing_roots
        .as_ref()
        .map_or(retained, |roots| roots[0]);
    let mut roots = [retained, commit.exported_root];
    let mut spans = vec![
        commit
            .fragment_span
            .expect("the incoming cold integer has a Fragment receipt"),
    ]
    .into_boxed_slice();
    let placements = [
        RegionSetHeapRootPlacement::Ordinary,
        RegionSetHeapRootPlacement::OffHeap,
    ];

    for kind in [
        RegionSetCollectionKind::Minor,
        RegionSetCollectionKind::Full,
    ] {
        let source = LiveB5Source::open(&owner).unwrap();
        assert_eq!(source.descriptor.cold_len, 1);
        assert_eq!(spans[0].cold_loci(), &[(0, reused_generation)]);
        let (slot, plan, _) = source.record_pointer(0).unwrap();
        assert_eq!(slot.generation, reused_generation);
        assert_eq!(slot.placement, HeapObjectPlacement::Fragment);
        assert_eq!(plan.kind, DescriptorRecordKind::ResidentPort);
        let mut cold_count = 0;
        literal_area_scan::visit_fragment_allocations(
            &source,
            &spans[0],
            |error| error,
            |allocation| {
                if matches!(
                    allocation,
                    literal_area_scan::FragmentAllocation::Cold { .. }
                ) {
                    cold_count += 1;
                }
                Ok::<_, B5RelocationRejection>(())
            },
        )
        .unwrap();
        assert_eq!(cold_count, 1);
        let collection = owner
            .compact_stopped_roots_with_admitted_layout_and_fragments(
                &domain.lease,
                kind,
                &mut roots,
                Some(RegionSetCollectionRootSelection::Placements(&placements)),
                &spans,
                |_| true,
                |_| 0,
            )
            .unwrap()
            .unwrap();
        spans = collection.retained_fragment_spans;
    }
    owner.close();
}

#[test]
fn fragment_span_append_keeps_hfrag_boundaries_when_cold_slots_reuse_lower_indices() {
    let domain = Domain::new();
    let owner = four_word_owner(&domain);
    let source = LiveB5Source::open(&owner).unwrap();
    let generation = source.marker().generation();
    let layout_generation = source.core.layout_generation;
    let mut original_cold = BuildVec::new_in(capture_allocator());
    original_cold.push((8, DescriptorSlotGeneration::INITIAL));
    // These synthetic coordinates test the prepared receipt's ordering law.
    // The source validation and relocation paths have separate owner tests.
    let original = RegionSetLiteralAreaFragmentSpan::from_committed_tail(
        generation,
        layout_generation,
        2,
        4,
        original_cold.into_boxed_slice(),
    )
    .unwrap();
    let mut appended_cold = BuildVec::new_in(capture_allocator());
    appended_cold.push((3, DescriptorSlotGeneration::INITIAL));
    let appended = RegionSetLiteralAreaFragmentSpan::from_committed_tail(
        generation,
        layout_generation,
        6,
        8,
        appended_cold.into_boxed_slice(),
    )
    .unwrap();
    let combined = original.prepare_append(&appended).unwrap();
    assert_eq!(combined.component_count(), 2);
    assert_eq!(
        combined.direct_ranges().collect::<Vec<_>>(),
        [(2, 4), (6, 8)]
    );
    assert_eq!(
        combined
            .cold_loci()
            .iter()
            .map(|(index, _)| *index)
            .collect::<Vec<_>>(),
        [8, 3]
    );
    owner.close();
}

#[test]
fn moving_message_fragment_reserves_cold_custody_before_commit() {
    for allocation in [None, Some(RegionSetIncomingMessageAllocation::new(64))] {
        let domain = Domain::new();
        let mut young = FreshDirectInput::empty();
        young.capacity = 4;
        let mut sender = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young,
                old: FreshDirectInput::empty(),
                resident_descriptors: vec![Some(cold_integer(1))].into_boxed_slice(),
                descriptor_capacity: 1,
            },
        )
        .unwrap();
        let source_root = {
            let mut state = RegionSetSegmentState::default();
            let mut segment = sender.open_segment(&mut state);
            build_young(&mut segment, |c| {
                c.alloc_tuple_from_slice(&[external_word(1)])
            })
            .unwrap()
            .unwrap()
        };
        let owned = sender
            .detach_fragment_root_batch_for_test(&domain.lease, &[source_root])
            .result
            .unwrap()
            .fragment
            .into_owned_roots()
            .unwrap()
            .into_terms()
            .collect::<Vec<_>>();
        let source_seat = owned.as_ptr();
        let prepare = || {
            OwnedTerm::prepare_same_vm_process_import_batch_borrowed(
                &owned,
                |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            )
            .unwrap()
            .with_incoming_message_allocation(allocation)
        };
        let mut receiver = four_word_owner(&domain);
        let existing_root = {
            let seven = receiver.small_word(7).unwrap();
            let mut state = RegionSetSegmentState::default();
            let mut segment = receiver.open_segment(&mut state);
            build_young(&mut segment, |c| {
                c.alloc_tuple_from_slice(&[seven, seven, seven])
            })
            .unwrap()
            .unwrap()
        };
        let before = owner_projection_state(&receiver);
        let base = RegionSetFragmentInstallVHeapBase::default();
        if allocation.is_none() {
            let mut reservations = 0;
            let failure = receiver
                .install_prepared_same_vm_owned_term_import_batch_with_fragment_slot(
                    &domain.lease,
                    Box::new([existing_root]),
                    prepare(),
                    base,
                    || {
                        reservations += 1;
                        Err(RegionSetTermBuildRejection::Allocation)
                    },
                )
                .unwrap_err();
            assert_eq!(reservations, 1);
            assert_eq!(
                failure.rejection,
                RegionSetFragmentInstallRejection::AllocationFailure
            );
            assert!(!failure.retirement_incident);
            assert_eq!(owner_projection_state(&receiver), before);
            assert_eq!(owned.as_ptr(), source_seat);
        }
        let mut reservations = 0;
        let commit = receiver
            .install_prepared_same_vm_owned_term_import_batch_with_fragment_slot(
                &domain.lease,
                Box::new([existing_root]),
                prepare(),
                base,
                || {
                    reservations += 1;
                    Ok(())
                },
            )
            .unwrap();
        assert_eq!(reservations, usize::from(allocation.is_none()));
        assert_eq!(commit.report.placed_in_fragment, allocation.is_none());
        let source = LiveB5Source::open(&receiver).unwrap();
        if let Some(span) = commit.fragment_span.as_ref() {
            assert_eq!(span.owner_generation(), source.marker().generation());
            assert_eq!(span.layout_generation(), source.core.layout_generation);
            assert_eq!(span.direct_range(), (4, 6));
            assert_eq!(span.cold_loci().len(), 1);
            let (index, generation) = span.cold_loci()[0];
            let (slot, plan, _) = source.record_pointer(index).unwrap();
            assert_eq!(slot.generation, generation);
            assert_eq!(slot.placement, HeapObjectPlacement::Fragment);
            assert_eq!(plan.kind, DescriptorRecordKind::ResidentPort);
        } else {
            assert!(allocation.is_some());
        }
        assert_eq!(source.marker().generation(), before.identity.0);
        assert_ne!(source.marker().epoch(), before.identity.1);
        assert_ne!(
            owner_projection_state(&receiver).base_address,
            before.base_address
        );
        if let Some(span) = commit.fragment_span {
            // The imported tuple and its integer descriptor are deliberately absent
            // from the collection roots. Their original hfrag receipt still
            // retains both allocations through every physical mode.
            let mut live_roots = commit
                .rewritten_existing_roots
                .map_or_else(|| vec![existing_root], |roots| roots.into_vec());
            live_roots.push(receiver.small_word(7).unwrap());
            let placements = [
                RegionSetHeapRootPlacement::Ordinary,
                RegionSetHeapRootPlacement::OffHeap,
            ];
            let mut spans = vec![span].into_boxed_slice();
            let gross = receiver.heap_word_observation();
            let (visible, _, _) = receiver
                .heap_word_observation_for_roots_with_placements(
                    &domain.lease,
                    &live_roots,
                    Some(&placements),
                    &spans,
                )
                .unwrap();
            assert_eq!(gross.young_words - visible.young_words, 6);
            for kind in [
                RegionSetCollectionKind::Minor,
                RegionSetCollectionKind::Full,
                RegionSetCollectionKind::Hibernate,
            ] {
                let previous = LiveB5Source::open(&receiver)
                    .unwrap()
                    .core
                    .layout_generation;
                let collection = if kind == RegionSetCollectionKind::Minor {
                    let before_refusal = owner_projection_state(&receiver);
                    let deferred = receiver
                        .compact_stopped_roots_with_admitted_layout_and_fragments(
                            &domain.lease,
                            kind,
                            &mut live_roots,
                            Some(RegionSetCollectionRootSelection::Placements(&placements)),
                            &spans,
                            |excluded| {
                                assert_eq!(excluded.young_fragment_words_before, 6);
                                false
                            },
                            |_| unreachable!("refused collection has no layout"),
                        )
                        .unwrap()
                        .unwrap_err();
                    assert_eq!(owner_projection_state(&receiver), before_refusal);
                    receiver
                        .resume_deferred_collection_with_layout_and_fragments(
                            &domain.lease,
                            &mut live_roots,
                            deferred,
                            &spans,
                            |_| 0,
                        )
                        .unwrap()
                } else {
                    receiver
                        .compact_stopped_roots_with_admitted_layout_and_fragments(
                            &domain.lease,
                            kind,
                            &mut live_roots,
                            Some(RegionSetCollectionRootSelection::Placements(&placements)),
                            &spans,
                            |_| true,
                            |_| 0,
                        )
                        .unwrap()
                        .unwrap()
                };
                spans = collection.retained_fragment_spans;
                assert_eq!(spans.len(), 1);
                let after = LiveB5Source::open(&receiver).unwrap();
                assert_eq!(after.core.layout_generation, previous + 1);
                assert_eq!(spans[0].layout_generation(), after.core.layout_generation);
                let mut direct = 0;
                let mut cold = 0;
                literal_area_scan::visit_fragment_allocations(
                    &after,
                    &spans[0],
                    |error| error,
                    |allocation| {
                        match allocation {
                            literal_area_scan::FragmentAllocation::Direct { .. } => direct += 1,
                            literal_area_scan::FragmentAllocation::Cold { .. } => cold += 1,
                        }
                        Ok::<_, B5RelocationRejection>(())
                    },
                )
                .unwrap();
                assert_eq!((direct, cold), (1, 1));
                assert_eq!(after.descriptor.young_fragment_words, 2);
                assert_eq!(
                    after.descriptor.young_survivor_words + 2,
                    after.descriptor.young_len
                );
            }
        }
        receiver.close();
        sender.close();
    }
}

#[test]
fn segment_cons_append_preserves_aliases_and_capacity_miss() {
    let domain = Domain::new();
    let mut owner = four_word_owner(&domain);
    let seven = owner.small_word(7).unwrap();
    let eight = owner.small_word(8).unwrap();
    let nine = owner.small_word(9).unwrap();
    let before = owner_projection_state(&owner);
    let mut state = RegionSetSegmentState::default();
    let mut segment = owner.open_segment(&mut state);
    assert!(matches!(
        build_young(&mut segment, |c| c
            .alloc_cons(ExecutionWord::non_value(), nil_word())),
        Err(RegionSetTermBuildRejection::InvalidBuiltTerm)
    ));
    let alias = build_young(&mut segment, |c| c.alloc_cons(seven, nil_word()))
        .unwrap()
        .expect("the first cell fits");
    let second = build_young(&mut segment, |c| c.alloc_cons(eight, alias))
        .unwrap()
        .expect("the second cell fits");
    assert!(segment.with_term_ref(alias, |_| ()).is_ok());
    assert!(segment.with_term_ref(second, |_| ()).is_ok());
    let full = owner_projection_state(segment.owner());
    assert_eq!(full.base_address, before.base_address);
    assert!(matches!(
        build_young(&mut segment, |c| c.alloc_cons(nine, second)),
        Ok(None)
    ));
    assert_eq!(owner_projection_state(segment.owner()), full);
    owner.close();
}

#[test]
fn segment_tuple_append_preserves_aliases_and_capacity_miss() {
    let domain = Domain::new();
    let mut owner = four_word_owner(&domain);
    let seven = owner.small_word(7).unwrap();
    let before = owner_projection_state(&owner);
    let mut state = RegionSetSegmentState::default();
    let mut segment = owner.open_segment(&mut state);
    assert!(matches!(
        build_young(&mut segment, |c| c
            .alloc_tuple_from_slice(&[ExecutionWord::non_value()])),
        Err(RegionSetTermBuildRejection::InvalidBuiltTerm)
    ));
    let first = build_young(&mut segment, |c| c.alloc_tuple_from_slice(&[seven]))
        .unwrap()
        .expect("the first tuple fits");
    let second = build_young(&mut segment, |c| c.alloc_tuple_from_slice(&[first]))
        .unwrap()
        .expect("the second tuple fits");
    assert!(segment.with_term_ref(first, |_| ()).is_ok());
    assert!(segment.with_term_ref(second, |_| ()).is_ok());
    let full = owner_projection_state(segment.owner());
    assert_eq!(full.base_address, before.base_address);
    assert!(matches!(
        build_young(&mut segment, |c| c.alloc_tuple_from_slice(&[second])),
        Ok(None)
    ));
    assert_eq!(owner_projection_state(segment.owner()), full);
    owner.close();
}

#[test]
fn lexical_peer_graph_copy_preserves_aliases_and_miss_owners() {
    let domain = Domain::new();
    let build = || {
        let mut young = FreshDirectInput::empty();
        young.capacity = 4;
        RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young,
                old: FreshDirectInput::empty(),
                resident_descriptors: Box::new([]),
                descriptor_capacity: 0,
            },
        )
        .unwrap()
    };
    let mut sender = build();
    let mut receiver = build();
    let base = RegionSetFragmentInstallVHeapBase {
        young_binary_words: 0,
        old_binary_words: 0,
    };
    let seven = sender.small_word(7).expect("the fixture scalar fits");
    let root = {
        let mut state = RegionSetSegmentState::default();
        let mut segment = sender.open_segment(&mut state);
        build_young(&mut segment, |c| c.alloc_tuple_from_slice(&[seven]))
            .unwrap()
            .expect("the fixture tuple fits")
    };
    let source_before = owner_projection_state(&sender);
    let target_before = owner_projection_state(&receiver);
    let dropped =
        receiver.with_prepared_resident_graph_copy(&sender, &domain.lease, &[root], base, |loan| {
            assert!(loan.is_some());
            drop(loan);
        });
    assert!(dropped.is_ok());
    assert_eq!(owner_projection_state(&receiver), target_before);
    assert_eq!(owner_projection_state(&sender), source_before);
    let mut copied = receiver
        .try_copy_resident_graph_from(&sender, &domain.lease, &[root, root], base)
        .unwrap()
        .expect("the original two-word graph fits");
    let outputs = copied.take_cohort_outputs().unwrap();
    assert_eq!(outputs[0], outputs[1]);
    assert_ne!(outputs[0], root);
    assert_eq!(owner_projection_state(&sender), source_before);
    assert_eq!(
        owner_projection_state(&receiver).base_address,
        target_before.base_address
    );
    receiver
        .try_copy_resident_graph_from(&sender, &domain.lease, &[root], base)
        .unwrap()
        .unwrap();
    let full = owner_projection_state(&receiver);
    assert!(
        receiver
            .try_copy_resident_graph_from(&sender, &domain.lease, &[root], base)
            .unwrap()
            .is_none()
    );
    assert_eq!(owner_projection_state(&receiver), full);
    assert_eq!(owner_projection_state(&sender), source_before);
    let foreign = Domain::new();
    assert!(
        receiver
            .try_copy_resident_graph_from(&sender, &foreign.lease, &[root], base)
            .is_err()
    );
    assert_eq!(owner_projection_state(&receiver), full);
    sender.close();
    receiver.close();
}

#[test]
fn same_owner_message_copy_preserves_occurrences_and_strict_fit() {
    let domain = Domain::new();
    for (shared, words) in [(false, 3), (true, 43)] {
        for free in [words, words + 1] {
            let mut young = FreshDirectInput::empty();
            young.capacity = 128;
            let mut owner = RegionSetOwner::build(
                &domain.lease,
                FreshB5Input {
                    young,
                    old: FreshDirectInput::empty(),
                    resident_descriptors: Box::new([]),
                    descriptor_capacity: 0,
                },
            )
            .unwrap();
            let plan = PreparedTermBuildPlan::build(0, |builder, _| {
                let item = builder.small(7)?;
                let value = if shared {
                    let mut list = builder.nil()?;
                    for _ in 0..10 {
                        list = builder.cons(item, list)?;
                    }
                    builder.tuple(&[list, list])?
                } else {
                    builder.tuple(&[item, item])?
                };
                builder.select_result(value)
            })
            .unwrap()
            .prepare_same_vm_process_term_build_with_transient_pins(
                |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                0,
                0,
            )
            .unwrap();
            let base = RegionSetFragmentInstallVHeapBase::default();
            let root = owner
                .install_prepared_term_build(&domain.lease, Box::new([]), base, plan)
                .unwrap()
                .exported_root;
            let allocation =
                RegionSetIncomingMessageAllocation::new(free + 7).with_reserved_copy_words(7);
            let before = owner_projection_state(&owner);
            let mut work = 0;
            owner
                .with_prepared_same_owner_message_copy(
                    &domain.lease,
                    root,
                    base,
                    Some(allocation),
                    1,
                    &mut work,
                    |loan| assert!(loan.is_none()),
                )
                .unwrap();
            assert!(work <= 1);
            assert_eq!(owner_projection_state(&owner), before);
            let result = owner
                .with_prepared_same_owner_message_copy(
                    &domain.lease,
                    root,
                    base,
                    Some(allocation),
                    usize::MAX,
                    &mut 0,
                    |loan| {
                        let loan = loan.unwrap();
                        assert_eq!(loan.message_copy_words(0), Some(words));
                        assert_eq!(loan.requires_fragment_slot(), free == words);
                        loan.commit().unwrap()
                    },
                )
                .unwrap();
            assert_eq!(result.allocation_words, words);
            assert_eq!(result.fragment_words, if free == words { words } else { 0 });
            assert_ne!(root, result.exported_root);
            owner.close();
        }
    }
}

#[test]
fn scalar_tuple_copy_keeps_old_source_and_single_message_custody() {
    let domain = Domain::new();
    let build = || {
        let mut old = direct_input_with_capacity(3, 20, DirectStartShape::Boxed);
        old.words[1] = ObjectStorageWord::execution(ExecutionWord::empty_tuple());
        RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young: direct_input_with_capacity(0, 16, DirectStartShape::Boxed),
                old,
                resident_descriptors: Box::new([]),
                descriptor_capacity: 0,
            },
        )
        .unwrap()
    };
    let base = RegionSetFragmentInstallVHeapBase::default();
    let mut owner = build();
    let root = owner
        .direct_execution_word_for_test(DirectSpace::Old, 0, DirectKind::Boxed)
        .unwrap();
    let before = owner_projection_state(&owner);
    owner
        .with_prepared_same_owner_message_copy(
            &domain.lease,
            root,
            base,
            None,
            32,
            &mut 0,
            |loan| {
                drop(loan.unwrap());
            },
        )
        .unwrap();
    assert_eq!(owner_projection_state(&owner), before);
    let result = owner
        .with_prepared_same_owner_message_copy(
            &domain.lease,
            root,
            base,
            None,
            32,
            &mut 0,
            |loan| {
                let loan = loan.unwrap();
                assert_eq!(loan.message_copy_words(0), Some(3));
                assert!(loan.requires_fragment_slot());
                loan.commit_with_fragment_slot(|| Err(RegionSetTermBuildRejection::Allocation))
            },
        )
        .unwrap();
    assert!(matches!(
        result,
        Err(RegionSetTermBuildRejection::Allocation)
    ));
    assert_eq!(owner_projection_state(&owner), before);
    let mut work = 0;
    let result = owner
        .with_prepared_same_owner_message_copy(
            &domain.lease,
            root,
            base,
            None,
            32,
            &mut work,
            |loan| loan.unwrap().commit().unwrap(),
        )
        .unwrap();
    assert_eq!(work, 8);
    assert!(result.cohort_outputs.is_none());
    assert!(result.fragment_span.is_some());
    assert_eq!(result.fragment_words, 3);
    assert_ne!(root, result.exported_root);
    owner
        .with_term_ref(&domain.lease, result.exported_root, |copied| {
            owner
                .with_term_ref(&domain.lease, root, |original| {
                    assert_eq!(copied.exact_equal(&original), Ok(true))
                })
                .unwrap();
        })
        .unwrap();
    let mut receiver = build();
    let copy = receiver
        .with_prepared_resident_message_copy(&owner, &domain.lease, &[root], base, None, |loan| {
            loan.unwrap().commit().unwrap()
        })
        .unwrap();
    assert!(copy.cohort_outputs.is_none());
    assert!(copy.fragment_span.is_some());
    receiver
        .with_term_ref(&domain.lease, copy.exported_root, |copied| {
            owner
                .with_term_ref(&domain.lease, root, |original| {
                    assert_eq!(copied.exact_equal(&original), Ok(true))
                })
                .unwrap();
        })
        .unwrap();
    let mut ordinary = receiver
        .with_prepared_resident_graph_copy(&owner, &domain.lease, &[root], base, |loan| {
            loan.unwrap().commit().unwrap()
        })
        .unwrap();
    let outputs = ordinary.take_cohort_outputs().unwrap();
    assert_eq!(outputs.as_ref(), &[ordinary.exported_root]);
    let before_close = owner_projection_state(&receiver);
    let refused = receiver
        .with_prepared_resident_message_copy(&owner, &domain.lease, &[root], base, None, |loan| {
            loan.unwrap().commit_with_fragment_slot(|| {
                domain.owner.begin_close();
                Ok(())
            })
        })
        .unwrap();
    assert!(matches!(
        refused,
        Err(RegionSetTermBuildRejection::TermDomain(_))
    ));
    assert_eq!(owner_projection_state(&receiver), before_close);
    receiver.close();
    owner.close();
}

#[test]
fn lexical_peer_message_copy_uses_repeated_edges_and_strict_fit() {
    let domain = Domain::new();
    let build = |capacity| {
        let mut young = FreshDirectInput::empty();
        young.capacity = capacity;
        RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young,
                old: FreshDirectInput::empty(),
                resident_descriptors: Box::new([]),
                descriptor_capacity: 0,
            },
        )
        .unwrap()
    };
    let mut sender = build(128);
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let item = builder.small(7)?;
        let mut list = builder.nil()?;
        for _ in 0..10 {
            list = builder.cons(item, list)?;
        }
        let pair = builder.tuple(&[list, list])?;
        builder.select_result(pair)
    })
    .unwrap()
    .prepare_same_vm_process_term_build_with_transient_pins(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        0,
        0,
    )
    .unwrap();
    let base = RegionSetFragmentInstallVHeapBase::default();
    let root = sender
        .install_prepared_term_build(&domain.lease, Box::new([]), base, plan)
        .unwrap()
        .exported_root;
    assert_eq!(sender.heap_word_observation().young_words, 23);
    assert_eq!(
        sender
            .with_term_ref(&domain.lease, root, |term| term.flat_copy_words())
            .unwrap(),
        Ok(43),
    );
    let source_before = owner_projection_state(&sender);
    for (roots, free, expected_fragment) in [
        (&[root][..], Some(24), 43),
        (&[root][..], Some(43), 43),
        (&[root][..], Some(44), 0),
        (&[root, root][..], Some(44), 86),
        (&[root, root][..], Some(87), 0),
        (&[root][..], None, 43),
    ] {
        let mut receiver = build(128);
        let before = owner_projection_state(&receiver);
        let incoming = free.map(RegionSetIncomingMessageAllocation::new);
        receiver
            .with_prepared_resident_message_copy(
                &sender,
                &domain.lease,
                roots,
                base,
                incoming,
                |loan| {
                    drop(
                        loan.expect("the physical tail fits independently of the message decision"),
                    );
                },
            )
            .unwrap();
        assert_eq!(owner_projection_state(&receiver), before);
        let mut commit = receiver
            .with_prepared_resident_message_copy(
                &sender,
                &domain.lease,
                roots,
                base,
                incoming,
                |loan| loan.unwrap().commit().unwrap(),
            )
            .unwrap();
        let copied_words = 43 * roots.len();
        assert_eq!(commit.constructed_words, copied_words);
        assert_eq!(commit.allocation_words, copied_words);
        assert_eq!(commit.fragment_words, expected_fragment);
        let outputs = commit.take_cohort_outputs().unwrap();
        if outputs.len() == 2 {
            assert_ne!(outputs[0], outputs[1]);
        }
        for output in outputs.iter().copied() {
            let mut left = ExecutionWord::nil();
            let mut right = ExecutionWord::nil();
            assert!(
                receiver
                    .project_owner_tuple_element_into(output, 0, &mut left)
                    .unwrap()
            );
            assert!(
                receiver
                    .project_owner_tuple_element_into(output, 1, &mut right)
                    .unwrap()
            );
            assert_ne!(left, right);
            receiver
                .with_term_ref(&domain.lease, left, |first| {
                    receiver
                        .with_term_ref(&domain.lease, right, |second| {
                            assert!(first.exact_equal(&second).unwrap());
                        })
                        .unwrap();
                })
                .unwrap();
        }
        let after = receiver.heap_word_observation();
        assert_eq!(after.young_words, copied_words);
        assert_eq!(after.young_fragment_words, expected_fragment);
        assert_eq!(after.young_survivor_words, 0);
        assert_eq!(
            receiver.young_heap_word_len(),
            copied_words - expected_fragment
        );
        assert_eq!(
            owner_projection_state(&receiver).base_address,
            before.base_address
        );
        assert_eq!(owner_projection_state(&sender), source_before);
        let grown = receiver
            .grow_stopped(
                outputs.into_boxed_slice(),
                B5Growth {
                    young_capacity: 256,
                    old_capacity: 0,
                    cold_capacity: 0,
                },
            )
            .ok()
            .expect("physical growth preserves every incoming object class");
        assert_eq!(
            grown.owner.heap_word_observation().young_fragment_words,
            expected_fragment
        );
        assert_eq!(grown.owner.heap_word_observation().young_survivor_words, 0);
        let collected = grown
            .owner
            .collect_stopped_for(&domain.lease, grown.roots, B5CollectionMode::Full, None)
            .ok()
            .expect("actual collection consumes fragment placement once");
        let after = collected.owner.heap_word_observation();
        assert_eq!(after.young_words, copied_words);
        assert_eq!(after.young_fragment_words, 0);
        assert_eq!(after.young_survivor_words, copied_words);
        assert_eq!(after.old_words, 0);
        assert_eq!(owner_projection_state(&sender), source_before);
        collected.owner.close();
    }
    let mut receiver = build(32);
    let before = owner_projection_state(&receiver);
    receiver
        .with_prepared_resident_message_copy(
            &sender,
            &domain.lease,
            &[root],
            base,
            Some(RegionSetIncomingMessageAllocation::new(44)),
            |loan| assert!(loan.is_none(), "the actual flattened tail does not fit"),
        )
        .unwrap();
    assert_eq!(owner_projection_state(&receiver), before);
    assert_eq!(owner_projection_state(&sender), source_before);
    receiver.close();
    sender.close();
}

#[test]
fn lexical_peer_message_copy_canonical_empty_tuple_has_no_storage() {
    let domain = Domain::new();
    let sender = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let mut receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let root = ExecutionWord::empty_tuple();
    let base = RegionSetFragmentInstallVHeapBase::default();
    let mut commit = receiver
        .with_prepared_resident_message_copy(
            &sender,
            &domain.lease,
            &[root, root],
            base,
            Some(RegionSetIncomingMessageAllocation::new(0)),
            |loan| {
                loan.expect("canonical leaves need no destination capacity")
                    .commit()
                    .unwrap()
            },
        )
        .unwrap();
    assert_eq!(commit.constructed_words, 0);
    assert_eq!(commit.allocation_words, 0);
    assert_eq!(commit.fragment_words, 0);
    let outputs = commit.take_cohort_outputs().unwrap();
    assert_eq!(outputs.as_ref(), &[root, root]);
    assert_eq!(receiver.young_word_len(), 0);
    sender.close();
    receiver.close();
}

#[test]
fn same_owner_message_conversion_grows_with_original_roots_and_copy_purpose() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let mut list = builder.nil()?;
        for value in 1..=20 {
            let head = builder.small(value)?;
            list = builder.cons(head, list)?;
        }
        let payload = builder.tuple(&[list, list, list, list])?;
        builder.select_result(payload)
    })
    .unwrap()
    .prepare_same_vm_process_term_build_with_transient_pins(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        0,
        0,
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
    let before = owner_projection_state(&owner);
    let prepare = |owner: &mut RegionSetOwner| {
        owner
            .with_prepared_same_owner_message_conversion(
                &domain.lease,
                source,
                None,
                RegionSetFragmentInstallVHeapBase::default(),
                |attempt| match attempt {
                    RegionSetSameOwnerMessageConversionAttempt::Fit(_) => {
                        panic!("four copies cannot fit beside the original shared list")
                    }
                    RegionSetSameOwnerMessageConversionAttempt::NeedsInventory(pending) => pending,
                },
            )
            .unwrap()
    };
    let refused_pending = prepare(&mut owner);
    let refused = owner.install_prepared_same_owner_message_conversion_growing(
        &domain.lease,
        Box::new([source]),
        TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([])).unwrap(),
        RegionSetFragmentInstallVHeapBase::default(),
        refused_pending,
    );
    assert!(matches!(
        refused,
        Err(RegionSetTermBuildRejection::InvalidBuiltTerm)
    ));
    assert_eq!(owner_projection_state(&owner), before);

    let refused_pending = prepare(&mut owner);
    arm_exact_box_overcapacity_fault();
    let refused = owner.install_prepared_same_owner_message_conversion_growing(
        &domain.lease,
        Box::new([source]),
        TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([0])).unwrap(),
        RegionSetFragmentInstallVHeapBase::default(),
        refused_pending,
    );
    assert!(matches!(
        refused,
        Err(RegionSetTermBuildRejection::Allocation)
    ));
    assert_eq!(owner_projection_state(&owner), before);

    let pending = prepare(&mut owner);
    assert_eq!(pending.fragment_words(), 4 * 20 * 2 + 5);
    assert!(pending.requires_fragment_slot());
    let mut commit = owner
        .install_prepared_same_owner_message_conversion_growing(
            &domain.lease,
            Box::new([source]),
            TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([0])).unwrap(),
            RegionSetFragmentInstallVHeapBase::default(),
            pending,
        )
        .unwrap();
    assert_eq!(commit.fragment_words, 4 * 20 * 2 + 5);
    assert!(commit.fragment_span.is_some());
    assert!(
        owner_projection_state(&owner).descriptor.young_capacity > before.descriptor.young_capacity
    );
    let original = commit.rewritten_existing_roots.take().unwrap()[0];
    let output = commit.take_cohort_outputs().unwrap()[0];
    for root in [original, output] {
        let mut first = ExecutionWord::non_value();
        assert!(
            owner
                .project_owner_tuple_element_into(root, 0, &mut first)
                .unwrap()
        );
        assert!(matches!(
            first.decode(),
            Ok(DecodedExecutionWord::Direct(_))
        ));
    }
    let mut first = ExecutionWord::non_value();
    let mut second = ExecutionWord::non_value();
    assert!(
        owner
            .project_owner_tuple_element_into(output, 0, &mut first)
            .unwrap()
    );
    assert!(
        owner
            .project_owner_tuple_element_into(output, 1, &mut second)
            .unwrap()
    );
    assert_ne!(
        first, second,
        "ordinary message copy expands shared occurrences"
    );
    owner.close();
}

#[test]
fn same_owner_message_conversion_copies_literal_area_label_independently() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let (literal, _probe) = fragments.tuple_root(&[7, 9]);
    let mutation =
        crate::ResidentPersistentTermStoreVersion::new(domain.owner.fragment_publication_domain())
            .put(
                OwnedTerm::portable_small(1).unwrap(),
                literal.into_persistent_term_owned().unwrap(),
            )
            .unwrap();
    let published_area = mutation
        .candidate_literal_area()
        .expect("the binding has an original literal area")
        .clone();
    published_area.enable_admission().unwrap();
    let version = mutation.into_version().unwrap();
    let literal = version
        .lookup(OwnedTerm::portable_small(1).unwrap())
        .unwrap()
        .unwrap();
    let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
        vec![literal],
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
    )
    .unwrap();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let imported_root = owner
        .install_prepared_same_vm_owned_term_import_batch(
            &domain.lease,
            Box::new([]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap()
        .exported_roots[0];
    let original_area_slot = literal_area_binding_slot(&owner, imported_root, &published_area);
    let grown = owner
        .grow_stopped_inner(
            Some(&domain.lease),
            Box::new([imported_root]),
            B5Growth {
                young_capacity: 64,
                old_capacity: 0,
                cold_capacity: 16,
            },
            RelocationFaultSelector::default(),
        )
        .unwrap_or_else(|failure| panic!("literal area capacity: {:?}", failure.rejection));
    owner = grown.owner;
    let root = grown.roots[0];
    assert_eq!(
        literal_area_binding_slot(&owner, root, &published_area),
        original_area_slot,
        "growth keeps the exact published area binding"
    );
    let original = owner_projection_state(&owner);
    let mut commit = owner
        .with_prepared_same_owner_message_conversion(
            &domain.lease,
            root,
            Some(root),
            RegionSetFragmentInstallVHeapBase::default(),
            |attempt| match attempt {
                RegionSetSameOwnerMessageConversionAttempt::Fit(loan) => loan.commit().unwrap(),
                RegionSetSameOwnerMessageConversionAttempt::NeedsInventory(_) => {
                    panic!("one two-element label fits the explicit vacant tail")
                }
            },
        )
        .unwrap();
    let outputs = commit.take_cohort_outputs().unwrap();
    assert_eq!(outputs[0], root, "the message payload retains its literal");
    assert_ne!(
        outputs[1], root,
        "the trace label has ordinary copy purpose"
    );
    assert!(matches!(
        outputs[1].decode(),
        Ok(DecodedExecutionWord::Direct(_))
    ));
    let mut second = ExecutionWord::non_value();
    assert!(
        owner
            .project_owner_tuple_element_into(outputs[1], 1, &mut second)
            .unwrap()
    );
    assert_eq!(second, ExecutionWord::small(9).unwrap());
    assert_eq!(
        original.descriptor.cold_len,
        owner_projection_state(&owner).descriptor.cold_len
    );
    owner.close();
}

#[test]
fn same_owner_message_conversion_copies_literal_area_direct_leaf_labels() {
    let domain = Domain::new();
    let references = [
        domain.vm.mint_ref_words(&[1]).unwrap(),
        domain.vm.mint_ref_words(&[1, 2, 3]).unwrap(),
        domain.vm.mint_ref_words(&[1, 2, 3, 4]).unwrap(),
        domain.vm.mint_ref_words(&[1, 2, 3, 4, 5]).unwrap(),
    ];
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let mut fields = vec![
            builder.float(-0.0)?,
            builder.float(1.5)?,
            builder.bigint(NumBigInt::from(1_u64) << 59_usize)?,
            builder.bigint(NumBigInt::from(1_u64) << 80_usize)?,
            builder.bigint(-(NumBigInt::from(1_u64) << 1024_usize))?,
        ];
        for reference in &references {
            fields.push(builder.reference(reference.clone())?);
        }
        let tuple = builder.tuple(&fields)?;
        builder.select_result(tuple)
    })
    .unwrap()
    .prepare_same_vm_process_term_build_with_transient_pins(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        0,
        0,
    )
    .unwrap();
    let mut source = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let root = source
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap()
        .exported_root;
    let literal = source
        .detach_fragment_root_batch_for_test(&domain.lease, &[root])
        .result
        .unwrap()
        .fragment
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    source.close();
    let mutation =
        crate::ResidentPersistentTermStoreVersion::new(domain.owner.fragment_publication_domain())
            .put(OwnedTerm::portable_small(1).unwrap(), literal)
            .unwrap();
    let area = mutation.candidate_literal_area().unwrap().clone();
    let version = publish_persistent_term_mutation(mutation);
    let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
        vec![
            version
                .lookup(OwnedTerm::portable_small(1).unwrap())
                .unwrap()
                .unwrap(),
        ],
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
    )
    .unwrap();
    let mut young = FreshDirectInput::empty();
    young.capacity = 256;
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young,
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            descriptor_capacity: 16,
        },
    )
    .unwrap();
    let root = owner
        .install_prepared_same_vm_owned_term_import_batch(
            &domain.lease,
            Box::new([]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap()
        .exported_roots[0];
    literal_area_binding_slot(&owner, root, &area);
    // Destination physical extents differ from the Fragment shells and from
    // semantic heap charges, especially for BigInt and four-ID references.
    let extents = [
        (2, 2),
        (2, 2),
        (3, 2),
        (4, 3),
        (19, 18),
        (3, 3),
        (3, 3),
        (4, 3),
        (4, 4),
    ];
    let compound_extent = extents.iter().fold((10, 10), |(direct, semantic), (d, s)| {
        (direct + d, semantic + s)
    });
    for (index, (direct, semantic)) in extents.into_iter().chain([compound_extent]).enumerate() {
        let mut label = root;
        if index < extents.len() {
            assert!(
                owner
                    .project_owner_tuple_element_into(root, index, &mut label)
                    .unwrap()
            );
        }
        literal_area_binding_slot(&owner, label, &area);
        let before = owner_projection_state(&owner);
        let mut commit = owner
            .with_prepared_same_owner_message_conversion(
                &domain.lease,
                root,
                Some(label),
                RegionSetFragmentInstallVHeapBase::default(),
                |attempt| match attempt {
                    RegionSetSameOwnerMessageConversionAttempt::Fit(loan) => loan.commit().unwrap(),
                    RegionSetSameOwnerMessageConversionAttempt::NeedsInventory(_) => {
                        panic!("the literal label fits the reserved direct tail")
                    }
                },
            )
            .unwrap();
        assert_eq!(commit.constructed_words, direct);
        assert_eq!(commit.allocation_words, semantic);
        assert_eq!(commit.fragment_words, semantic);
        let outputs = commit.take_cohort_outputs().unwrap();
        assert_eq!(outputs[0], root, "the payload keeps its literal backing");
        assert_ne!(outputs[1], label, "the label gets a fresh ordinary copy");
        assert!(matches!(
            outputs[1].decode(),
            Ok(DecodedExecutionWord::Direct(_))
        ));
        let after = owner_projection_state(&owner);
        assert_eq!(
            after.descriptor.young_len - before.descriptor.young_len,
            direct
        );
        assert_eq!(after.descriptor.cold_len, before.descriptor.cold_len);
        let source = LiveB5Source::open_region_set_detach(&owner).unwrap();
        let MessageMeasure::Ready(measured) =
            YoungCursor::measure_message_root(&source, label, true, false, direct, 0, None, &mut 0)
                .unwrap()
        else {
            panic!("direct literal labels need no cold slots");
        };
        assert_eq!(measured.direct_words, direct);
        assert_eq!(measured.cold_slots, 0);
        assert_eq!(measured.allocation_words, semantic);
        owner
            .with_owner_term_ref(outputs[1], |copied| {
                owner
                    .with_owner_term_ref(label, |original| {
                        assert_eq!(copied.exact_equal(&original), Ok(true));
                    })
                    .unwrap();
                if index == 0 {
                    assert_eq!(
                        copied.exact_f64().unwrap().unwrap().to_bits(),
                        (-0.0_f64).to_bits()
                    );
                }
            })
            .unwrap();
        if (5..9).contains(&index) {
            assert_resident_ref(&owner, outputs[1], &references[index - 5]);
        }
    }
    owner.close();
}

#[test]
fn same_owner_message_conversion_copies_activated_literal_label_independently() {
    let domain = Domain::new();
    let cohort = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&EtfTerm::Tuple(vec![
                EtfTerm::SmallInteger(7),
                EtfTerm::SmallInteger(9),
            ]))],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let published_area = cohort
        .resident_literal_area()
        .expect("the activated module owns one immutable literal area")
        .clone();
    // This fixture simulates runtime publication. Standalone activation alone
    // deliberately remains copy-only.
    published_area.enable_admission().unwrap();
    let mut young = FreshDirectInput::empty();
    young.capacity = 64;
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young,
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            descriptor_capacity: 16,
        },
    )
    .unwrap();
    let root = owner
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([]),
            prepare_module_literal_batch(&cohort, &[0], &domain.lease),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap()
        .exported_roots[0];
    assert_eq!(
        literal_area_binding_slot(&owner, root, &published_area),
        1,
        "the label starts in the actual published area binding"
    );
    let mut commit = owner
        .with_prepared_same_owner_message_conversion(
            &domain.lease,
            root,
            Some(root),
            RegionSetFragmentInstallVHeapBase::default(),
            |attempt| match attempt {
                RegionSetSameOwnerMessageConversionAttempt::Fit(loan) => loan.commit().unwrap(),
                RegionSetSameOwnerMessageConversionAttempt::NeedsInventory(_) => {
                    panic!("one two-element label fits the explicit vacant tail")
                }
            },
        )
        .unwrap();
    let outputs = commit.take_cohort_outputs().unwrap();
    assert_eq!(outputs[0], root, "the payload retains its area object");
    assert_ne!(outputs[1], root);
    let mut first = ExecutionWord::non_value();
    assert!(
        owner
            .project_owner_tuple_element_into(outputs[1], 0, &mut first)
            .unwrap()
    );
    assert_eq!(first, ExecutionWord::small(7).unwrap());
    owner.close();
}

#[test]
fn same_owner_message_conversion_keeps_zero_word_cohort_without_carrier() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let before = owner_projection_state(&owner);
    for (root, label) in [
        (
            ExecutionWord::empty_tuple(),
            Some(ExecutionWord::empty_tuple()),
        ),
        (ExecutionWord::empty_tuple(), None),
        (ExecutionWord::nil(), None),
    ] {
        let mut commit = owner
            .with_prepared_same_owner_message_conversion(
                &domain.lease,
                root,
                label,
                RegionSetFragmentInstallVHeapBase::default(),
                |attempt| match attempt {
                    RegionSetSameOwnerMessageConversionAttempt::Fit(loan) => {
                        assert_eq!(loan.fragment_words(), 0);
                        assert!(!loan.requires_fragment_slot());
                        loan.commit_with_fragment_slot(|| panic!("zero-word copy has no carrier"))
                            .unwrap()
                    }
                    RegionSetSameOwnerMessageConversionAttempt::NeedsInventory(_) => {
                        panic!("zero-word copy cannot require growth")
                    }
                },
            )
            .unwrap();
        let outputs = commit.take_cohort_outputs().unwrap();
        assert_eq!(outputs.len(), if label.is_some() { 2 } else { 1 });
        assert_eq!(outputs[0], root);
        if let Some(label) = label {
            assert_eq!(outputs[1], label);
        }
        assert_eq!(owner_projection_state(&owner), before);
    }
    owner.close();
}

#[test]
fn lexical_peer_message_copy_copies_unpublished_module_literal() {
    let domain = Domain::new();
    let mut young = FreshDirectInput::empty();
    young.capacity = 64;
    let mut receiver = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young,
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            descriptor_capacity: 0,
        },
    )
    .unwrap();
    let mut sender = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let literal = EtfTerm::Tuple(vec![EtfTerm::SmallInteger(7), EtfTerm::SmallInteger(9)]);
    let cohort = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&literal)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    // No runtime publisher has enabled this area, so module installation
    // materializes an ordinary direct tuple in the process heap.
    let base = RegionSetFragmentInstallVHeapBase::default();
    let root = sender
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([]),
            prepare_module_literal_batch(&cohort, &[0], &domain.lease),
            base,
        )
        .unwrap()
        .exported_roots[0];
    assert!(matches!(root.decode(), Ok(DecodedExecutionWord::Direct(_))));
    sender
        .with_owner_term_ref(root, |term| {
            assert_eq!(term.tuple_arity().unwrap(), Some(2));
            assert_eq!(
                term.with_tuple_element(0, |value| value.as_small())
                    .unwrap(),
                Some(Some(7))
            );
            assert_eq!(
                term.with_tuple_element(1, |value| value.as_small())
                    .unwrap(),
                Some(Some(9))
            );
        })
        .unwrap();
    let source_before = owner_projection_state(&sender);
    let before = owner_projection_state(&receiver);
    receiver
        .with_prepared_resident_message_copy(&sender, &domain.lease, &[root], base, None, |loan| {
            assert!(
                loan.is_some(),
                "an unpublished module literal is copied as an ordinary tuple"
            );
            // Dropping the staged loan exercises copy preparation without
            // publishing into either owner.
        })
        .unwrap();
    let owned = sender
        .detach_fragment_root_batch_for_test(&domain.lease, &[root])
        .result
        .unwrap()
        .fragment
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    for allocation in [None, Some(RegionSetIncomingMessageAllocation::new(64))] {
        let mut retained = Some(vec![owned.clone()]);
        let commit = receiver
            .try_install_same_vm_incoming_message_batch(
                &domain.lease,
                &mut retained,
                |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                allocation,
                base,
            )
            .unwrap()
            .unwrap()
            .expect("the ordinary tuple copy fits the receiver's vacant tail");
        assert!(
            retained.is_none(),
            "a committed copy consumes its source batch"
        );
        assert_eq!(commit.exported_roots.len(), 1);
        let copied = commit.exported_roots[0];
        assert!(matches!(
            copied.decode(),
            Ok(DecodedExecutionWord::Direct(_))
        ));
        receiver
            .with_owner_term_ref(copied, |term| {
                assert_eq!(term.tuple_arity().unwrap(), Some(2));
                assert_eq!(
                    term.with_tuple_element(0, |value| value.as_small())
                        .unwrap(),
                    Some(Some(7))
                );
                assert_eq!(
                    term.with_tuple_element(1, |value| value.as_small())
                        .unwrap(),
                    Some(Some(9))
                );
            })
            .unwrap();
    }
    assert_ne!(owner_projection_state(&receiver), before);
    assert_eq!(owner_projection_state(&sender), source_before);
    sender.close();
    receiver.close();
}

#[test]
fn lexical_peer_message_copy_preserves_literal_area_through_fallback() {
    let domain = Domain::new();
    let inline_bytes = vec![0x31; 64];
    let large_bytes = vec![0x42; 1024];
    let mut partial_bytes = vec![0xa5; 65];
    *partial_bytes.last_mut().unwrap() = 0xa0;
    let literal = EtfTerm::Tuple(vec![
        EtfTerm::Binary(inline_bytes.clone()),
        EtfTerm::Binary(large_bytes.clone()),
        EtfTerm::BitBinary(erly_etf::BitBinary::new(partial_bytes.clone(), 3).unwrap()),
    ]);
    let cohort = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&literal)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let area = cohort
        .resident_literal_area()
        .expect("the activated image owns one resident literal area")
        .clone();
    // Simulate runtime publication so the sender retains the actual area root.
    area.enable_admission().unwrap();
    let mut sender = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let base = RegionSetFragmentInstallVHeapBase::default();
    let root = sender
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([]),
            prepare_module_literal_batch(&cohort, &[0], &domain.lease),
            base,
        )
        .unwrap()
        .exported_roots[0];
    assert!(matches!(
        root.decode(),
        Ok(DecodedExecutionWord::External(_))
    ));
    let source_before = owner_projection_state(&sender);
    let expected = [
        (512_u64, inline_bytes.as_slice(), true),
        (8192_u64, large_bytes.as_slice(), false),
        (515_u64, partial_bytes.as_slice(), false),
    ];

    for allocation in [Some(RegionSetIncomingMessageAllocation::new(64)), None] {
        let mut young = FreshDirectInput::empty();
        young.capacity = 128;
        let mut receiver = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young,
                old: FreshDirectInput::empty(),
                resident_descriptors: Box::new([]),
                descriptor_capacity: 8,
            },
        )
        .unwrap();
        let receiver_before = owner_projection_state(&receiver);
        receiver
            .with_prepared_resident_message_copy(
                &sender,
                &domain.lease,
                &[root],
                base,
                allocation,
                |loan| assert!(loan.is_none(), "a peer must retain literal provenance"),
            )
            .unwrap();
        assert_eq!(owner_projection_state(&receiver), receiver_before);
        assert_eq!(owner_projection_state(&sender), source_before);

        let mut session = sender
            .start_owned_root_group_fragment_detach(&domain.lease, vec![root])
            .unwrap();
        finish_fragment_detach_session_for_test(&sender, &domain.lease, &mut session);
        let mut publication = sender
            .prepare_fragment_root_batch_detach_publication(&domain.lease, session)
            .unwrap();
        let owned = publication.take_owned_roots().unwrap().collect::<Vec<_>>();
        sender
            .pin_fragment_root_batch_detach_publication(&domain.lease, &publication)
            .result
            .unwrap();
        let mut retained = Some(owned);
        assert!(
            receiver
                .try_install_same_vm_incoming_message_batch(
                    &domain.lease,
                    &mut retained,
                    |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                    allocation,
                    base,
                )
                .unwrap()
                .unwrap()
                .is_none()
        );
        assert_eq!(owner_projection_state(&receiver), receiver_before);
        let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
            retained.take().unwrap(),
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        )
        .unwrap()
        .with_incoming_message_allocation(allocation);
        let commit = receiver
            .install_prepared_same_vm_owned_term_import_batch(
                &domain.lease,
                Box::new([]),
                prepared,
                base,
            )
            .unwrap();
        let copied = commit.exported_roots[0];
        assert_eq!(literal_area_binding_slot(&receiver, copied, &area), 1);
        if allocation.is_none() {
            area.close_admission();
            assert_eq!(literal_area_binding_slot(&receiver, copied, &area), 1);
        }

        for (index, (expected_bits, expected_bytes, expected_inline)) in expected.iter().enumerate()
        {
            let mut value = ExecutionWord::non_value();
            assert!(
                receiver
                    .project_owner_tuple_element_into(copied, index, &mut value)
                    .unwrap()
            );
            let observed = receiver
                .with_owner_term_ref(value, |term| {
                    assert_eq!(term.bitstring_bit_len().unwrap(), Some(*expected_bits));
                    assert_eq!(term.bitstring_is_inline().unwrap(), Some(*expected_inline));
                    let mut builder = BinaryBuilder::try_with_bit_capacity(
                        usize::try_from(*expected_bits).unwrap(),
                    )
                    .unwrap();
                    assert_eq!(
                        term.push_bitstring_into(&mut builder, None, 1)
                            .unwrap()
                            .unwrap(),
                        *expected_bits
                    );
                    builder.finish_bits()
                })
                .unwrap();
            assert_eq!(observed.0, expected_bytes.to_vec());
            assert_eq!(observed.1, *expected_bits);
        }
        assert_eq!(owner_projection_state(&receiver).descriptor.cold_len, 1);
        assert_eq!(owner_projection_state(&sender), source_before);
        receiver.close();
    }
    sender.close();
}

#[test]
fn lexical_peer_message_copy_declines_nested_literal_without_mutation() {
    let domain = Domain::new();
    let literal = EtfTerm::Tuple(vec![EtfTerm::SmallInteger(7)]);
    let cohort = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&literal)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    cohort
        .resident_literal_area()
        .unwrap()
        .enable_admission()
        .unwrap();
    let mut sender = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let base = RegionSetFragmentInstallVHeapBase::default();
    let root = sender
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([]),
            prepare_module_literal_batch(&cohort, &[0], &domain.lease),
            base,
        )
        .unwrap()
        .exported_roots[0];
    let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
        let value = builder.existing(roots.get(0).unwrap())?;
        let wrapper = builder.tuple(&[value])?;
        builder.select_result(wrapper)
    })
    .unwrap()
    .prepare_same_vm_process_term_build_with_transient_pins(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        0,
        1,
    )
    .unwrap();
    let wrapper = sender
        .install_prepared_term_build(&domain.lease, Box::new([root]), base, plan)
        .unwrap()
        .exported_root;
    let mut young = FreshDirectInput::empty();
    young.capacity = 64;
    let mut receiver = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young,
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            descriptor_capacity: 4,
        },
    )
    .unwrap();
    let before_sender = owner_projection_state(&sender);
    let before_receiver = owner_projection_state(&receiver);
    for roots in [
        vec![wrapper],
        vec![ExecutionWord::small(1).unwrap(), wrapper],
    ] {
        receiver
            .with_prepared_resident_message_copy(
                &sender,
                &domain.lease,
                &roots,
                base,
                None,
                |loan| assert!(loan.is_none()),
            )
            .unwrap();
    }
    assert_eq!(owner_projection_state(&sender), before_sender);
    assert_eq!(owner_projection_state(&receiver), before_receiver);
    sender.close();
    receiver.close();
}

#[test]
fn lexical_peer_message_copy_refuses_flattened_overflow_without_mutation() {
    let domain = Domain::new();
    let build = || {
        let mut young = FreshDirectInput::empty();
        young.capacity = 256;
        RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young,
                old: FreshDirectInput::empty(),
                resident_descriptors: Box::new([]),
                descriptor_capacity: 0,
            },
        )
        .unwrap()
    };
    let mut sender = build();
    let mut receiver = build();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let mut value = builder.small(7)?;
        for _ in 0..65 {
            value = builder.tuple(&[value, value])?;
        }
        builder.select_result(value)
    })
    .unwrap()
    .prepare_same_vm_process_term_build_with_transient_pins(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        0,
        0,
    )
    .unwrap();
    let base = RegionSetFragmentInstallVHeapBase::default();
    let root = sender
        .install_prepared_term_build(&domain.lease, Box::new([]), base, plan)
        .unwrap()
        .exported_root;
    assert_eq!(sender.heap_word_observation().young_words, 195);
    let source_before = owner_projection_state(&sender);
    let target_before = owner_projection_state(&receiver);
    let refused = receiver.with_prepared_resident_message_copy(
        &sender,
        &domain.lease,
        &[root],
        base,
        Some(RegionSetIncomingMessageAllocation::new(usize::MAX)),
        |_| panic!("overflow refuses before any commit loan is offered"),
    );
    assert_eq!(refused, Err(RegionSetTermBuildRejection::Capacity));
    assert_eq!(owner_projection_state(&receiver), target_before);
    assert_eq!(owner_projection_state(&sender), source_before);
    assert!(sender.with_term_ref(&domain.lease, root, |_| ()).is_ok());
    // The original detached arrival must refuse the same compact DAG before
    // allocating or publishing its exponentially expanded destination graph.
    let detached = sender
        .detach_fragment_root_batch_for_test(&domain.lease, &[root])
        .result
        .unwrap();
    let owned = detached
        .fragment
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
        vec![owned],
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
    )
    .unwrap()
    .with_incoming_message_allocation(Some(RegionSetIncomingMessageAllocation::new(usize::MAX)));
    let failure = receiver
        .install_prepared_same_vm_owned_term_import_batch(
            &domain.lease,
            Box::new([]),
            prepared,
            base,
        )
        .expect_err("the actual incoming copy refuses overflow before publication");
    assert_eq!(
        failure.rejection,
        RegionSetFragmentInstallRejection::Capacity
    );
    assert!(!failure.retirement_incident);
    assert_eq!(owner_projection_state(&receiver), target_before);
    assert_eq!(owner_projection_state(&sender), source_before);
    assert!(sender.with_term_ref(&domain.lease, root, |_| ()).is_ok());
    sender.close();
    receiver.close();
}

#[test]
fn bounded_cons_builder_grows_once_then_preserves_unselected_root_coordinates() {
    let scalar = PreparedTermBuildPlan::build(0, |builder, _| {
        let result = builder.small(17)?;
        builder.select_result(result)
    })
    .unwrap();
    let scalar = scalar
        .prepare_same_vm_process_term_build(
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
        )
        .unwrap();
    let domain = Domain::new();
    let mut scalar_owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let scalar_commit = scalar_owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            scalar,
        )
        .unwrap();
    assert_eq!(scalar_commit.constructed_objects, 0);
    assert_eq!(scalar_commit.constructed_words, 0);
    assert_eq!(
        scalar_commit.exported_root,
        ExecutionWord::small(17).unwrap()
    );
    scalar_owner.close();
    let mut owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let young = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let old = owner
        .direct_execution_word_for_test(DirectSpace::Old, 0, DirectKind::Cons)
        .unwrap();
    let make_plan = || {
        PreparedTermBuildPlan::build(2, |builder, roots| {
            let head = builder.existing(roots.get(0).unwrap())?;
            let mut tail = builder.existing(roots.get(1).unwrap())?;
            for _ in 0..8 {
                tail = builder.cons(head, tail)?;
            }
            builder.select_result(tail)
        })
        .unwrap()
    };
    let plan = make_plan();
    let appended_plan = make_plan()
        .prepare_same_vm_process_term_build_with_transient_pins(
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            0,
            2,
        )
        .unwrap();
    let plan = plan
        .prepare_same_vm_process_term_build_with_transient_pins(
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            0,
            2,
        )
        .unwrap();
    let base = RegionSetFragmentInstallVHeapBase {
        young_binary_words: 71,
        old_binary_words: 83,
    };
    let plan = match owner.try_install_prepared_term_tail_build(
        &domain.lease,
        &[young, old],
        plan,
        base,
    ) {
        Ok(Err(plan)) => plan,
        _ => panic!("the complete cons recipe survives its capacity miss"),
    };
    // The slow caller supplies its complete collector prefix. This case
    // uses the same roots as the selected cohort, as ordinary source pins
    // would be appended and rebound by the GC facade.
    let grown = owner
        .install_prepared_term_build(&domain.lease, Box::new([young, old]), base, plan)
        .unwrap();
    let rewritten = grown.rewritten_existing_roots.unwrap();
    let identity = owner.root_scan_identity(&domain.lease).unwrap();
    assert!(owner.shallow_validate_root_word(&identity, young).is_err());
    let preserved_old = rewritten[1];
    let first = grown.exported_root;
    // The local-tail entry reaches the cons writer without admitting the
    // unselected old root into a complete moving inventory.
    let appended = match owner.try_install_prepared_term_tail_build(
        &domain.lease,
        &[rewritten[0], first],
        appended_plan,
        base,
    ) {
        Ok(Ok(commit)) => commit,
        Ok(Err(_)) => panic!("the fitting bounded cons plan must use the local tail writer"),
        Err((_, rejection)) => panic!("bounded cons tail refused: {rejection:?}"),
    };
    assert!(appended.rewritten_existing_roots.is_none());
    let after = owner.root_scan_identity(&domain.lease).unwrap();
    assert!(identity.same_publication(&after));
    owner
        .shallow_validate_root_word(&after, preserved_old)
        .unwrap();
    owner.shallow_validate_root_word(&after, first).unwrap();
    assert_eq!(appended.constructed_objects, 8);
    assert_eq!(appended.replacement_young_binary_words, 71);
    owner
        .with_owner_term_ref(appended.exported_root, |list| {
            assert_eq!(
                list.visit_list(32, |_| true).unwrap(),
                RegionSetListVisit::Proper { elements: 17 }
            );
        })
        .unwrap();
    // A one-tuple ordinary result uses spare capacity without moving an
    // unselected nested list or changing binary heap accounting.
    let tuple_plan = || {
        PreparedTermBuildPlan::build(1, |builder, roots| {
            let nested = builder.existing(roots.get(0).unwrap())?;
            let scalar = builder.small(29)?;
            let result = builder.tuple(&[nested, scalar])?;
            builder.select_result(result)
        })
        .unwrap()
        .prepare_same_vm_process_term_build_with_transient_pins(
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            0,
            1,
        )
        .unwrap()
    };
    let before_tuple = owner.root_scan_identity(&domain.lease).unwrap();
    let before_state = owner_projection_state(&owner);
    let mut malformed = tuple_plan();
    let field = match &prepared_graph(&malformed).nodes[0] {
        TermBuildNode::Tuple { fields } => fields[0],
        _ => unreachable!(),
    };
    prepared_graph_mut(&mut malformed).values[field] = PreparedTermBuildValue::ExistingRoot(9);
    assert!(
        owner
            .install_prepared_term_build(
                &domain.lease,
                Box::new([first, preserved_old]),
                base,
                malformed,
            )
            .is_err()
    );
    assert_eq!(owner_projection_state(&owner), before_state);
    let tuple = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([first, preserved_old]),
            base,
            tuple_plan(),
        )
        .unwrap();
    assert!(tuple.rewritten_existing_roots.is_none());
    assert!(before_tuple.same_publication(&owner.root_scan_identity(&domain.lease).unwrap()));
    assert_eq!(tuple.replacement_young_binary_words, 71);
    assert_eq!(tuple.replacement_old_binary_words, 83);
    owner
        .shallow_validate_root_word(&before_tuple, preserved_old)
        .unwrap();
    owner
        .with_owner_term_ref(tuple.exported_root, |value| {
            assert_eq!(value.tuple_arity().unwrap(), Some(2));
            value
                .with_tuple_element(0, |nested| {
                    assert_eq!(
                        nested.visit_list(32, |_| true).unwrap(),
                        RegionSetListVisit::Proper { elements: 9 }
                    );
                })
                .unwrap()
                .unwrap();
        })
        .unwrap();
    // Longer sealed cons results use the same generic tail writer. A
    // capacity miss preserves the plan and every source before growth.
    let count = (LiveB5Source::open(&owner)
        .unwrap()
        .descriptor
        .young_capacity
        / 2
        + 1)
    .max(65);
    let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
        let mut tail = builder.existing(roots.get(0).unwrap())?;
        for index in (0..count).rev() {
            let head = builder.small(i64::try_from(index).unwrap())?;
            tail = builder.cons(head, tail)?;
        }
        builder.select_result(tail)
    })
    .unwrap();
    let plan = plan
        .prepare_same_vm_process_term_build_with_transient_pins(
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            0,
            1,
        )
        .unwrap();
    let before = owner_projection_state(&owner);
    let plan = match owner.try_install_prepared_term_tail_build(&domain.lease, &[first], plan, base)
    {
        Ok(Err(plan)) => plan,
        _ => panic!("the complete long cons plan survives its capacity miss"),
    };
    assert_eq!(owner_projection_state(&owner), before);
    let source = LiveB5Source::open(&owner).unwrap();
    let capacity = source.descriptor.young_len + count * 2;
    let old_capacity = source.descriptor.old_capacity;
    let cold_capacity = source.descriptor.cold_capacity;
    let grown = owner
        .grow_stopped(
            Box::new([first, preserved_old, tuple.exported_root]),
            B5Growth {
                young_capacity: capacity,
                old_capacity,
                cold_capacity,
            },
        )
        .unwrap_or_else(|_| panic!("reserve genuine capacity for the retained cons plan"));
    let mut owner = grown.owner;
    let first = grown.roots[0];
    let unselected = grown.roots[1];
    let before = owner.root_scan_identity(&domain.lease).unwrap();
    let allocation = super::b5_families::physical_identity(&owner);
    let appended =
        match owner.try_install_prepared_term_tail_build(&domain.lease, &[first], plan, base) {
            Ok(Ok(commit)) => commit,
            _ => panic!("a long sealed cons result fits the original generic tail"),
        };
    assert_eq!(super::b5_families::physical_identity(&owner), allocation);
    assert!(before.same_publication(&owner.root_scan_identity(&domain.lease).unwrap()));
    assert!(appended.rewritten_existing_roots.is_none());
    owner.shallow_validate_root_word(&before, first).unwrap();
    owner
        .shallow_validate_root_word(&before, unselected)
        .unwrap();
    assert_eq!(appended.constructed_objects, count);
    assert_eq!(appended.replacement_young_binary_words, 71);
    assert_eq!(appended.replacement_old_binary_words, 83);
    owner
        .with_owner_term_ref(appended.exported_root, |list| {
            assert_eq!(
                list.visit_list(count + 9, |_| true).unwrap(),
                RegionSetListVisit::Proper {
                    elements: count + 9
                }
            );
        })
        .unwrap();
    owner.close();
}

#[test]
fn direct_term_builder_rewrites_complete_roots_and_links_existing_values_atomically() {
    assert!(matches!(
        TermBuildRootMap::from_complete_inventory_ordinals(2, Box::new([0, 2])),
        Err(TermBuildRootMapRejection::OutOfRange {
            local_ordinal: 1,
            complete_ordinal: 2,
            complete_root_count: 2,
        })
    ));
    assert!(matches!(
        TermBuildRootMap::from_complete_inventory_ordinals(2, Box::new([1, 1])),
        Err(TermBuildRootMapRejection::Duplicate {
            first_local_ordinal: 0,
            second_local_ordinal: 1,
            complete_ordinal: 1,
        })
    ));
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let young = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let old = owner
        .direct_execution_word_for_test(DirectSpace::Old, 0, DirectKind::Cons)
        .unwrap();
    let stale = [young, old];
    let plan = PreparedTermBuildPlan::build(2, |builder, roots| {
        let young = builder.existing(roots.get(0).unwrap())?;
        let old = builder.existing(roots.get(1).unwrap())?;
        let value = builder.small(29)?;
        let nil = builder.nil()?;
        let list = builder.cons(value, nil)?;
        let linked = builder.cons(young, list)?;
        let result = builder.tuple(&[old, linked])?;
        builder.select_result(result)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(2, Box::new([0, 1])).unwrap(),
    )
    .unwrap();
    let commit = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([young, old]),
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 71,
                old_binary_words: 83,
            },
            plan,
        )
        .unwrap();
    assert_eq!(commit.constructed_objects, 3);
    assert_eq!(commit.constructed_words, 7);
    assert_eq!(commit.replacement_young_binary_words, 71);
    assert_eq!(commit.replacement_old_binary_words, 83);
    assert!(!commit.retirement_incident);
    let rewritten = commit.rewritten_existing_roots.unwrap();
    assert_eq!(rewritten.len(), 2);
    let identity = owner.root_scan_identity(&domain.lease).unwrap();
    for word in rewritten.iter().copied() {
        owner.shallow_validate_root_word(&identity, word).unwrap();
    }
    for word in stale {
        assert!(owner.shallow_validate_root_word(&identity, word).is_err());
    }

    owner
        .with_owner_term_ref(commit.exported_root, |result| {
            assert_eq!(result.tuple_arity().unwrap(), Some(2));
            result
                .with_tuple_element(0, |existing_old| {
                    assert_eq!(existing_old.tuple_arity().unwrap(), None);
                    existing_old
                        .with_cons(|head, tail| {
                            assert!(head.is_nil());
                            assert!(tail.is_nil());
                        })
                        .unwrap()
                        .unwrap();
                })
                .unwrap()
                .unwrap();
            result
                .with_tuple_element(1, |linked| {
                    linked
                        .with_cons(|existing_young, list| {
                            assert_eq!(existing_young.tuple_arity().unwrap(), Some(1));
                            list.with_cons(|head, tail| {
                                assert_eq!(head.as_small(), Some(29));
                                assert!(tail.is_nil());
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
        .unwrap();
    // The first compound capacity miss leaves a vacant tail for the
    // next association append. The unrelated old root is not inventoried.
    let before = owner.root_scan_identity(&domain.lease).unwrap();
    let next = PreparedTermBuildPlan::build(1, |builder, roots| {
        let previous = builder.existing(roots.get(0).unwrap())?;
        let value = builder.small(31)?;
        let association = builder.tuple(&[value, previous])?;
        let nil = builder.nil()?;
        let list = builder.cons(association, nil)?;
        builder.select_result(list)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([0])).unwrap(),
    )
    .unwrap();
    let appended = match owner.try_install_prepared_term_tail_build(
        &domain.lease,
        &[commit.exported_root],
        next,
        RegionSetFragmentInstallVHeapBase {
            young_binary_words: 71,
            old_binary_words: 83,
        },
    ) {
        Ok(Ok(commit)) => commit,
        _ => panic!("compound growth leaves a fitting association tail"),
    };
    assert!(before.same_publication(&owner.root_scan_identity(&domain.lease).unwrap()));
    assert!(appended.rewritten_existing_roots.is_none());
    assert_eq!(appended.constructed_objects, 2);
    assert_eq!(appended.constructed_words, 5);
    assert_eq!(appended.replacement_young_binary_words, 71);
    assert_eq!(appended.replacement_old_binary_words, 83);
    for word in rewritten.iter().copied().chain([commit.exported_root]) {
        owner.shallow_validate_root_word(&before, word).unwrap();
    }
    owner
        .with_owner_term_ref(appended.exported_root, |list| {
            list.with_cons(|head, tail| {
                assert!(tail.is_nil());
                head.with_tuple_element(0, |value| assert_eq!(value.as_small(), Some(31)))
                    .unwrap()
                    .unwrap();
            })
            .unwrap()
            .unwrap();
        })
        .unwrap();

    // Independently selected graphs and duplicate outputs survive the same
    // moving transaction without a temporary aggregation tuple.
    let mut cohort_owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let make_cohort = || {
        PreparedTermBuildCohortPlan::build(1, |builder, roots| {
            let existing = builder.existing(roots.get(0).unwrap())?;
            let first = builder.small(37)?;
            let second = builder.small(41)?;
            let nil = builder.nil()?;
            let left = builder.cons(first, nil)?;
            let right = builder.cons(second, nil)?;
            builder.select_cohort_results(&[left, right, existing, left])?;
            assert!(matches!(
                builder.select_result(existing),
                Err(RegionSetTermBuildRejection::ResultSelection)
            ));
            Ok(())
        })
        .unwrap()
        .into_transaction_plan()
        .prepare_same_vm_process_term_build_with_transient_pins(
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            0,
            1,
        )
        .unwrap()
    };
    let cohort = cohort_owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([ExecutionWord::small(43).unwrap()]),
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 0,
                old_binary_words: 0,
            },
            make_cohort(),
        )
        .unwrap();
    let outputs = cohort.cohort_outputs.unwrap();
    assert_eq!(outputs.len(), 4);
    assert_eq!(outputs[0], outputs[3]);
    assert_eq!(outputs[2], ExecutionWord::small(43).unwrap());
    for (word, expected) in outputs[..2].iter().copied().zip([37, 41]) {
        cohort_owner
            .with_owner_term_ref(word, |value| {
                value
                    .with_cons(|head, tail| {
                        assert_eq!(head.as_small(), Some(expected));
                        assert!(tail.is_nil());
                    })
                    .unwrap()
                    .unwrap();
            })
            .unwrap();
    }
    cohort_owner.close();

    // A refusal after resolving every output retains the exact ordered
    // plan and source pins. Retrying publishes the whole cohort once.
    let mut fitting_owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: direct_input_with_capacity(0, 64, DirectStartShape::Cons),
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            descriptor_capacity: 4,
        },
    )
    .unwrap();
    let seed = PreparedTermBuildPlan::build(0, |builder, _| {
        let binary = builder.binary(OwnedBinaryBytes::from_vec(vec![0x61; 128]))?;
        builder.select_result(binary)
    })
    .unwrap()
    .prepare_same_vm_process_term_build_with_transient_pins(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        0,
        0,
    )
    .unwrap();
    let seed = fitting_owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            seed,
        )
        .unwrap();
    let binary_plan = PreparedTermBuildCohortPlan::build(1, |builder, roots| {
        let binary = builder.binary(OwnedBinaryBytes::from_vec(vec![0x73; 128]))?;
        let existing = builder.existing(roots.get(0).unwrap())?;
        builder.select_cohort_results(&[binary, existing, binary])
    })
    .unwrap()
    .into_transaction_plan()
    .prepare_same_vm_process_term_build_with_transient_pins(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        0,
        1,
    )
    .unwrap();
    let pin = seed.exported_root;
    let before = fitting_owner.root_scan_identity(&domain.lease).unwrap();
    let retained = match fitting_owner.try_install_prepared_term_tail_build(
        &domain.lease,
        &[pin],
        binary_plan,
        RegionSetFragmentInstallVHeapBase {
            young_binary_words: usize::MAX,
            old_binary_words: 0,
        },
    ) {
        Err((plan, _rejection)) => plan,
        _ => panic!("binary accounting overflow must preserve the cohort plan"),
    };
    assert!(before.same_publication(&fitting_owner.root_scan_identity(&domain.lease).unwrap()));
    assert_eq!(
        prepared_graph(&retained)
            .cohort_outputs
            .as_ref()
            .unwrap()
            .values
            .len(),
        3
    );
    let retried = match fitting_owner.try_install_prepared_term_tail_build(
        &domain.lease,
        &[pin],
        retained,
        RegionSetFragmentInstallVHeapBase {
            young_binary_words: seed.replacement_young_binary_words,
            old_binary_words: 0,
        },
    ) {
        Ok(Ok(commit)) => commit,
        _ => panic!("the same admitted binary cohort fits after accounting refusal"),
    };
    let outputs = retried.cohort_outputs.unwrap();
    assert_eq!(outputs.len(), 3);
    assert_eq!(outputs[0], outputs[2]);
    assert_eq!(outputs[1], pin);
    fitting_owner
        .with_owner_term_ref(outputs[0], |value| {
            assert_eq!(
                value.copy_aligned_bitstring_bytes().unwrap().unwrap(),
                vec![0x73; 128]
            );
        })
        .unwrap();
    fitting_owner.close();
    owner.close();
}

#[test]
fn direct_term_builder_shallow_tuple_update_stages_values_and_rejects_shape() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: direct_input(4, DirectStartShape::Boxed),
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            descriptor_capacity: 0,
        },
    )
    .unwrap();
    let source = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let complete_roots = Box::new([
        source,
        ExecutionWord::small(17).unwrap(),
        ExecutionWord::small(29).unwrap(),
    ]);
    let plan = PreparedTermBuildPlan::build(3, |builder, roots| {
        let source = builder.existing(roots.get(0).unwrap())?;
        let first = builder.existing(roots.get(1).unwrap())?;
        let final_value = builder.existing(roots.get(2).unwrap())?;
        let result = builder.tuple_update(source, 3, &[(1, first), (1, final_value)])?;
        builder.select_result(result)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(3, Box::new([0, 1, 2])).unwrap(),
    )
    .unwrap();
    let commit = owner
        .install_prepared_term_build(
            &domain.lease,
            complete_roots,
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap();
    assert_eq!(commit.constructed_objects, 1);
    assert_eq!(commit.constructed_words, 4);
    owner
        .with_owner_term_ref(commit.exported_root, |tuple| {
            assert_eq!(tuple.tuple_arity().unwrap(), Some(3));
            tuple
                .with_tuple_element(0, |value| assert!(value.is_nil()))
                .unwrap()
                .unwrap();
            tuple
                .with_tuple_element(1, |value| assert_eq!(value.as_small(), Some(29)))
                .unwrap()
                .unwrap();
            tuple
                .with_tuple_element(2, |value| assert!(value.is_nil()))
                .unwrap()
                .unwrap();
        })
        .unwrap();

    let rewritten_source = commit.rewritten_existing_roots.unwrap()[0];
    let before = owner_projection_state(&owner);
    let identity = owner.root_scan_identity(&domain.lease).unwrap();
    let invalid = PreparedTermBuildPlan::build(1, |builder, roots| {
        let source = builder.existing(roots.get(0).unwrap())?;
        let result = builder.tuple_update(source, 4, &[])?;
        builder.select_result(result)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([0])).unwrap(),
    )
    .unwrap();
    let failure = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([rewritten_source]),
            RegionSetFragmentInstallVHeapBase::default(),
            invalid,
        )
        .unwrap_err();
    assert_eq!(
        failure,
        RegionSetTermBuildRejection::TupleUpdateSource {
            expected: 4,
            observed: Some(3),
        }
    );
    assert_eq!(owner_projection_state(&owner), before);
    owner
        .shallow_validate_root_word(&identity, rewritten_source)
        .unwrap();
    owner.close();
}

#[test]
fn direct_term_builder_installs_external_and_wire_local_funs() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let creator = domain.vm.mint_pid(0, 0).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let external = builder.external_fun(
            Atom::from_utf8(b"lists").unwrap(),
            Atom::from_utf8(b"reverse").unwrap(),
            1,
        )?;
        let captured = builder.small(41)?;
        let local = builder.local_fun(
            Atom::from_utf8(b"wire_fun").unwrap(),
            creator.clone(),
            2,
            7,
            5,
            91,
            [0x5a; 16],
            &[captured],
        )?;
        let loaded = builder.loaded_local_fun(
            Atom::from_utf8(b"loaded_fun").unwrap(),
            Atom::from_utf8(b"-run/1-fun-0-").unwrap(),
            creator.clone(),
            1,
            23,
            11,
            -9,
            37,
            Some([0xa5; 16]),
            &[captured],
        )?;
        // A DREAM constructed input can omit the digest. Standard OTP
        // NEW_FUN headers always carry it, and removed FUN_EXT is rejected.
        let missing_digest = builder.loaded_local_fun(
            Atom::from_utf8(b"loaded_fun").unwrap(),
            Atom::from_utf8(b"-run/1-fun-0-").unwrap(),
            creator.clone(),
            1,
            24,
            12,
            -17,
            99,
            None,
            &[captured],
        )?;
        let result = builder.tuple(&[external, local, loaded, missing_digest])?;
        builder.select_result(result)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |atom| -> Result<AtomIndex, core::convert::Infallible> {
            Ok(atom_registry::intern_atom(&atom))
        },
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
        .with_owner_term_ref(commit.exported_root, |tuple| {
            tuple
                .with_tuple_element(0, |external| {
                    assert_eq!(external.callable_arity().unwrap(), Some(1));
                })
                .unwrap()
                .unwrap();
            tuple
                .with_tuple_element(1, |local| {
                    assert_eq!(local.callable_arity().unwrap(), Some(2));
                })
                .unwrap()
                .unwrap();
            tuple
                .with_tuple_element(2, |loaded| {
                    let metadata = loaded
                        .fun_metadata()
                        .unwrap()
                        .expect("the loaded result is a local fun");
                    assert_eq!(metadata.module().atom().as_str(), "loaded_fun");
                    assert_eq!(metadata.function().atom().as_str(), "-run/1-fun-0-");
                    assert_eq!(metadata.creator(), Some(&creator));
                    assert_eq!(metadata.arity(), 1);
                    assert_eq!(metadata.fun_label(), 23);
                    assert_eq!(metadata.index(), 11);
                    assert_eq!(metadata.old_index(), -9);
                    assert_eq!(metadata.old_uniq(), 37);
                    assert_eq!(metadata.new_uniq(), Some(&[0xa5; 16]));
                    assert_eq!(metadata.environment_len(), 1);
                    assert_eq!(metadata.kind(), FunKind::Local);
                })
                .unwrap()
                .unwrap();
            tuple
                .with_tuple_element(3, |missing_digest| {
                    let metadata = missing_digest.fun_metadata().unwrap().unwrap();
                    assert_eq!(metadata.new_uniq(), None);
                    assert_eq!(metadata.module().atom().as_str(), "loaded_fun");
                    assert_eq!(metadata.function().atom().as_str(), "-run/1-fun-0-");
                    assert_eq!(metadata.creator(), Some(&creator));
                    assert_eq!(metadata.arity(), 1);
                    assert_eq!(metadata.fun_label(), 24);
                    assert_eq!(metadata.index(), 12);
                    assert_eq!(metadata.old_index(), -17);
                    assert_eq!(metadata.old_uniq(), 99);
                    assert_eq!(metadata.environment_len(), 1);
                    assert_eq!(metadata.kind(), FunKind::Local);
                    assert_eq!(missing_digest.callable_arity().unwrap(), Some(1));
                })
                .unwrap()
                .unwrap();
        })
        .unwrap();
    // Exhausted fun slots grow once, then the existing checked tail
    // writer preserves both retained roots and captured physical aliases.
    let mut retained = vec![commit.exported_root];
    for index in 0..2 {
        let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
            let captured = builder.existing(roots.get(0).unwrap())?;
            let fun = builder.loaded_local_fun(
                Atom::from_utf8(b"loaded_fun").unwrap(),
                Atom::from_utf8(b"-run/1-fun-0-").unwrap(),
                creator.clone(),
                1,
                23,
                11,
                -9,
                37,
                Some([0xa5; 16]),
                &[captured, captured],
            )?;
            builder.select_result(fun)
        })
        .unwrap()
        .prepare_same_vm_process_term_build(
            |atom| -> Result<AtomIndex, core::convert::Infallible> {
                Ok(atom_registry::intern_atom(&atom))
            },
            TermBuildRootMap::from_complete_inventory_ordinals(retained.len(), Box::new([0]))
                .unwrap(),
        )
        .unwrap();
        let identity = owner.owner_identity().unwrap();
        let prior_roots = retained.clone();
        let appended = owner
            .install_prepared_term_build(
                &domain.lease,
                retained.into_boxed_slice(),
                RegionSetFragmentInstallVHeapBase::default(),
                plan,
            )
            .unwrap();
        if index == 0 {
            retained = appended.rewritten_existing_roots.unwrap().into_vec();
            assert!(LiveB5Source::open(&owner).unwrap().descriptor.cold_capacity > 5);
        } else {
            assert!(appended.rewritten_existing_roots.is_none());
            assert_eq!(owner.owner_identity().unwrap(), identity);
            retained = prior_roots;
        }
        let projection = owner_projection_state(&owner);
        let unchanged = [ExecutionWord::small(71).unwrap(); 3];
        let mut wrong_length = unchanged;
        assert!(matches!(
            owner.project_owner_fun_environment_into(appended.exported_root, &mut wrong_length),
            Err(RegionSetTermProjectionRejection::TraversalControlMismatch)
        ));
        assert_eq!(wrong_length, unchanged);
        assert_eq!(owner_projection_state(&owner), projection);
        let unchanged = [ExecutionWord::small(73).unwrap(); 2];
        let mut nonfun_output = unchanged;
        assert!(
            !owner
                .project_owner_fun_environment_into(retained[0], &mut nonfun_output)
                .unwrap()
        );
        assert_eq!(nonfun_output, unchanged);
        assert_eq!(owner_projection_state(&owner), projection);
        let mut environment = [ExecutionWord::small(0).unwrap(); 2];
        assert!(
            owner
                .project_owner_fun_environment_into(appended.exported_root, &mut environment)
                .unwrap()
        );
        assert_eq!(environment, [retained[0], retained[0]]);
        assert_eq!(owner_projection_state(&owner), projection);
        owner
            .with_owner_term_ref(retained[0], |tuple| {
                tuple
                    .with_tuple_element(2, |fun| {
                        assert_eq!(fun.fun_metadata().unwrap().unwrap().fun_label(), 23);
                    })
                    .unwrap()
                    .unwrap();
            })
            .unwrap();
        retained.push(appended.exported_root);
    }
    owner.close();
}

#[test]
fn selected_fun_environment_projection_validates_only_the_selected_child() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let creator = domain.vm.mint_pid(0, 0).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let first = builder.small(17)?;
        let second = builder.small(29)?;
        let fun = builder.local_fun(
            Atom::from_utf8(b"selected_fun_env").unwrap(),
            creator,
            0,
            1,
            0,
            0,
            [0x5a; 16],
            &[first, second],
        )?;
        builder.select_result(fun)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |atom| -> Result<AtomIndex, core::convert::Infallible> {
            Ok(atom_registry::intern_atom(&atom))
        },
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

    let untouched = ExecutionWord::small(71).unwrap();
    let mut output = untouched;
    assert!(
        !owner
            .project_owner_fun_environment_element_into(
                ExecutionWord::small(3).unwrap(),
                0,
                &mut output,
            )
            .unwrap()
    );
    assert_eq!(output, untouched);
    assert_eq!(
        owner.project_owner_fun_environment_element_into(commit.exported_root, 2, &mut output),
        Err(
            RegionSetFunEnvironmentProjectionRejection::IndexOutOfBounds {
                index: 2,
                environment_len: 2,
            }
        )
    );
    assert_eq!(output, untouched);

    let DecodedExecutionWord::External(fun_reference) = commit.exported_root.decode().unwrap()
    else {
        panic!("the local fun must use a descriptor reference");
    };
    let slot = NonZeroU32::new(fun_reference.owner_slot()).unwrap();
    let (_, kind, _) = owner.validated_descriptor_locus(slot).unwrap();
    assert_eq!(kind, DescriptorRecordKind::ResidentFun);
    // The selected child names a well-formed external slot absent from this
    // owner, while all physical geometry remains valid.
    owner
        .overwrite_descriptor_child_for_test(
            slot,
            1,
            ExecutionWord::external(
                crate::execution_word::ExternalKind::Boxed,
                crate::execution_word::MAX_EXECUTION_EXTERNAL_OWNER_SLOT,
                0,
            )
            .unwrap(),
        )
        .unwrap();

    assert!(
        owner
            .project_owner_fun_environment_element_into(commit.exported_root, 0, &mut output)
            .unwrap()
    );
    assert_eq!(output, ExecutionWord::small(17).unwrap());

    output = untouched;
    assert_eq!(
        owner.project_owner_fun_environment_element_into(commit.exported_root, 1, &mut output),
        Err(RegionSetFunEnvironmentProjectionRejection::OwnerStorageMalformed)
    );
    assert_eq!(output, untouched);

    let mut bulk_output = [untouched; 2];
    assert_eq!(
        owner.project_owner_fun_environment_into(commit.exported_root, &mut bulk_output),
        Err(RegionSetTermProjectionRejection::OwnerStorageMalformed)
    );
    assert_eq!(bulk_output, [untouched; 2]);

    // External references are owner-relative words: they carry a slot, not
    // the original owner's generation. The empty current owner must reject
    // the now-absent slot without publishing anything to the caller.
    let empty_owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let mut foreign_output = untouched;
    assert_eq!(
        empty_owner.project_owner_fun_environment_element_into(
            commit.exported_root,
            0,
            &mut foreign_output,
        ),
        Err(RegionSetFunEnvironmentProjectionRejection::OwnerStorageMalformed)
    );
    assert_eq!(foreign_output, untouched);
    empty_owner.close();
    owner.close();
}

#[test]
fn lexical_map_list_visits_direct_values_after_collection() {
    let domain = Domain::new();
    let base_key = atom("base_sources").atom().clone();
    let overlay_key = atom("slist").atom().clone();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let first_key = builder.atom(base_key.clone())?;
        let second_key = builder.atom(overlay_key.clone())?;
        let nil = builder.nil()?;
        let first_value = builder.small(65)?;
        let second_value = builder.small(66)?;
        let first_list = builder.cons(first_value, nil)?;
        let second_list = builder.cons(second_value, nil)?;
        let mut pairs = vec![(first_key, first_list), (second_key, second_list)];
        for key in 0..33 {
            pairs.push((builder.small(key)?, builder.small(0)?));
        }
        let map = builder.canonical_map(
            &pairs,
            CanonicalMapBuildBudget::new(35, 35 * 35, 1_000_000, 1 << 20),
        )?;
        builder.select_result(map)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let root = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap()
        .exported_root;
    let mut roots = [root];
    for collect in [false, true] {
        if collect {
            owner
                .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Full, &mut roots)
                .unwrap();
        }
        for (key, expected) in [(&base_key, 65), (&overlay_key, 66)] {
            owner
                .with_owner_term_ref(roots[0], |map| {
                    let mut observed = Vec::new();
                    assert_eq!(
                        map.visit_atom_map_list(key, 4, |field| {
                            observed.push(field);
                            true
                        })
                        .unwrap(),
                        Some(RegionSetListVisit::Proper { elements: 1 })
                    );
                    assert_eq!(observed, vec![LexicalBoundedMapField::Small(expected)]);
                    assert_eq!(
                        map.atom_map_iodata(key).unwrap(),
                        Some(vec![expected as u8])
                    );
                })
                .unwrap();
        }
    }
    owner.close();
}

#[test]
fn lexical_list_visit_and_selected_walk_report_an_exact_cycle() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: direct_input(6, DirectStartShape::Cons),
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            descriptor_capacity: 0,
        },
    )
    .unwrap();
    let first = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Cons)
        .unwrap();
    let second = owner
        .direct_execution_word_for_test(DirectSpace::Young, 2, DirectKind::Cons)
        .unwrap();
    let third = owner
        .direct_execution_word_for_test(DirectSpace::Young, 4, DirectKind::Cons)
        .unwrap();
    owner
        .overwrite_direct_execution_for_test(DirectSpace::Young, 1, second)
        .unwrap();
    owner
        .overwrite_direct_execution_for_test(DirectSpace::Young, 3, third)
        .unwrap();
    owner
        .overwrite_direct_execution_for_test(
            DirectSpace::Young,
            5,
            ExecutionWord::small(99).unwrap(),
        )
        .unwrap();

    owner
        .with_owner_term_ref(first, |list| {
            let mut tail = None;
            let visit = list
                .visit_list(8, |item| {
                    if let RegionSetListItem::ImproperTail(value) = item {
                        tail = value.as_small();
                    }
                    true
                })
                .unwrap();
            assert_eq!(visit, RegionSetListVisit::Improper { elements: 3 });
            assert_eq!(tail, Some(99));
        })
        .unwrap();

    owner
        .overwrite_direct_execution_for_test(DirectSpace::Young, 5, first)
        .unwrap();
    owner
        .with_owner_term_ref(first, |list| {
            let mut visits = 0usize;
            let visit = list
                .visit_list(usize::MAX, |item| {
                    assert!(matches!(item, RegionSetListItem::Element(_)));
                    visits += 1;
                    true
                })
                .unwrap();
            assert_eq!(visit, RegionSetListVisit::Cycle { elements: 3 });
            assert_eq!(visits, 3);

            let walk = list
                .walk_selected(|event| match event {
                    RegionSetTermWalkEvent::Enter { value, .. } => {
                        if value.with_cons(|_, _| ()).unwrap().is_some() {
                            RegionSetTermWalkControl::ListCell
                        } else {
                            RegionSetTermWalkControl::Skip
                        }
                    }
                    RegionSetTermWalkEvent::Leave { .. } => RegionSetTermWalkControl::Skip,
                })
                .unwrap();
            assert_eq!(walk, RegionSetTermWalkVisit::Cycle { entered: 7 });
        })
        .unwrap();
    owner.close();
}

#[test]
fn direct_identity_admission_refusal_retries_and_fragment_copy_retains_vm_nodes() {
    let domain = Domain::new();
    let node = Atom::known("storage-qualified@identity.test");
    let pid = Pid::external(erly_symbols::Pid::new(node.clone(), 7, 3, 41));
    let port = Port::external(erly_symbols::Port::new(node.clone(), 29, 41));
    let reference = Ref::external(erly_symbols::Ref::new(node.clone(), 41, &[5, 6, 7]).unwrap());
    let payload = MagicPayload::new(Arc::new(17_u64));
    let normalized_creator = domain.vm.mint_pid(0, 0).unwrap();
    let plan = || {
        PreparedTermBuildPlan::build(0, |builder, _| {
            let pid_term = builder.pid(pid.clone())?;
            let port_term = builder.port(port.clone())?;
            let reference_term = builder.reference(reference.clone())?;
            let magic = builder.magic_reference(reference.clone(), payload.clone())?;
            let captured = builder.small(19)?;
            let fun = builder.local_fun(
                Atom::known("qualified_fun"),
                normalized_creator.clone(),
                1,
                7,
                5,
                91,
                [0x5a; 16],
                &[captured],
            )?;
            let result = builder.tuple(&[pid_term, port_term, reference_term, magic, fun])?;
            builder.select_result(result)
        })
        .unwrap()
        .prepare_same_vm_process_term_build(
            |atom| -> Result<AtomIndex, core::convert::Infallible> {
                Ok(atom_registry::intern_atom(&atom))
            },
            TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
        )
        .unwrap()
    };
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let before = owner_projection_state(&owner);
    domain.vm.fail_next_node_identity_admission();
    let refusal = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan(),
        )
        .unwrap_err();
    assert_eq!(refusal, RegionSetTermBuildRejection::Allocation);
    assert_eq!(owner_projection_state(&owner), before);
    assert_eq!(domain.vm.retained_node_identity_count(&node), 0);
    let commit = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan(),
        )
        .unwrap();
    // Pid, port, ordinary ref, and magic ref retain one VM membership each.
    // The accepted fun creator is normalized Internal; context-free source
    // clones retain no external membership.
    assert_eq!(domain.vm.retained_node_identity_count(&node), 4);
    let detached = owner
        .detach_fragment_root_batch_for_test(&domain.lease, &[commit.exported_root])
        .result
        .unwrap();
    owner.close();
    assert_eq!(domain.vm.retained_node_identity_count(&node), 4);
    let mut receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let received = receiver
        .install_fragment_root_batch(
            &domain.lease,
            Box::new([]),
            detached.fragment,
            1,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    assert_eq!(domain.vm.retained_node_identity_count(&node), 4);
    let mut pid_root = ExecutionWord::nil();
    assert!(
        receiver
            .project_owner_tuple_element_into(received.exported_roots[0], 0, &mut pid_root)
            .unwrap()
    );
    assert_resident_pid(&receiver, pid_root, &pid);
    receiver.close();
    assert_eq!(domain.vm.retained_node_identity_count(&node), 0);
}

#[test]
fn rootless_local_pid_uses_no_direct_words_or_cold_slots() {
    let domain = Domain::new();
    let pid = domain.vm.mint_pid((1 << 28) - 1, u32::MAX).unwrap();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let before = owner_projection_state(&owner);
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let value = builder.pid(pid.clone())?;
        builder.select_result(value)
    })
    .unwrap()
    .prepare_same_vm_process_term_build_with_transient_pins(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        0,
        0,
    )
    .unwrap()
    .into_owner_transfer()
    .restore();
    let commit = match owner.try_install_prepared_term_tail_build(
        &domain.lease,
        &[],
        plan,
        RegionSetFragmentInstallVHeapBase::default(),
    ) {
        Ok(Ok(commit)) => commit,
        _ => panic!("a local PID needs no vacant physical storage"),
    };
    assert_eq!(commit.constructed_words, 0);
    assert_eq!(commit.allocation_words, 0);
    assert_eq!(commit.constructed_objects, 0);
    assert_eq!(owner_projection_state(&owner), before);
    assert_resident_pid(&owner, commit.exported_root, &pid);
    let mut roots = [commit.exported_root];
    owner
        .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Full, &mut roots)
        .unwrap();
    assert_eq!(roots[0], commit.exported_root);
    assert_resident_pid(&owner, roots[0], &pid);
    let state = owner_projection_state(&owner);
    assert_eq!(state.descriptor.young_len, 0);
    assert_eq!(state.descriptor.old_len, 0);
    assert_eq!(state.descriptor.cold_len, 0);
}

#[test]
fn rootless_external_pid_append_preserves_capacity_miss_and_exact_domain() {
    fn plan(pid: Pid) -> PreparedTermBuild {
        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let pid = builder.pid(pid)?;
            builder.select_result(pid)
        })
        .unwrap();
        plan.prepare_same_vm_process_term_build_with_transient_pins(
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            0,
            0,
        )
        .unwrap()
        .into_owner_transfer()
        .restore()
    }
    let domain = Domain::new();
    let foreign = Domain::new();
    let pid = Pid::external(erly_symbols::Pid::new(
        Atom::known("rootless-external-pid@identity.test"),
        41,
        7,
        13,
    ));
    let mut owner = RegionSetOwner::build(&domain.lease, FreshB5Input::empty()).unwrap();
    let before = owner_projection_state(&owner);
    let pending = match owner.try_install_prepared_term_tail_build(
        &domain.lease,
        &[],
        plan(pid.clone()),
        RegionSetFragmentInstallVHeapBase::default(),
    ) {
        Ok(Err(plan)) => plan,
        _ => panic!("an empty owner returns the exact PID plan for complete-root growth"),
    };
    assert_eq!(owner_projection_state(&owner), before);
    assert!(matches!(
        owner.try_install_prepared_term_tail_build(
            &domain.lease,
            &[],
            plan(foreign.vm.mint_pid(41, 7).unwrap()),
            RegionSetFragmentInstallVHeapBase::default(),
        ),
        Err((_, RegionSetTermBuildRejection::PidIdentity))
    ));
    assert_eq!(owner_projection_state(&owner), before);
    assert!(matches!(
        owner.try_install_prepared_term_tail_build(
            &foreign.lease,
            &[],
            plan(pid.clone()),
            RegionSetFragmentInstallVHeapBase::default(),
        ),
        Err((_, RegionSetTermBuildRejection::TermDomain(_)))
    ));
    assert_eq!(owner_projection_state(&owner), before);
    let built = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            pending,
        )
        .unwrap();
    assert_resident_pid(&owner, built.exported_root, &pid);
    let descriptor = owner_projection_state(&owner).descriptor;
    let grown = owner
        .grow_stopped(
            Box::new([built.exported_root]),
            B5Growth {
                young_capacity: descriptor.young_capacity,
                old_capacity: descriptor.old_capacity,
                cold_capacity: descriptor.cold_capacity + 2,
            },
        )
        .ok()
        .expect("complete PID roots preserve identity during growth");
    owner = grown.owner;
    let before = owner_projection_state(&owner);
    let commit = match owner.try_install_prepared_term_tail_build(
        &domain.lease,
        &[],
        plan(pid.clone()),
        RegionSetFragmentInstallVHeapBase::default(),
    ) {
        Ok(Ok(commit)) => commit,
        _ => panic!("reserved PID record capacity appends without inventory"),
    };
    assert!(commit.rewritten_existing_roots.is_none());
    assert_eq!(
        owner_projection_state(&owner).base_address,
        before.base_address
    );
    assert_resident_pid(&owner, grown.roots[0], &pid);
    assert_resident_pid(&owner, commit.exported_root, &pid);
    owner.close();
}

#[test]
fn direct_term_builder_preserves_local_and_external_pid_identity_with_root_relocation() {
    let domain = Domain::new();
    let local = domain.vm.mint_pid(41, 7).unwrap();
    let node = NodeName::parse("builder-pid@identity.test").unwrap();
    let creation = 61;
    let external = Pid::external_with_lease(
        erly_symbols::Pid::new(Atom::known(node.as_str()), 73, 79, creation),
        ExternalNodeLease::acquire(node, creation),
    );
    let port = domain.vm.mint_port(83).unwrap();
    let reference = domain.vm.mint_ref_words(&[89, 97, 101]).unwrap();
    let alias = domain.vm.mint_pid_ref([17, 1 << 16, 0, 0x43, 0]).unwrap();
    let mut owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let stale = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let before = owner_projection_state(&owner);
    let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
        let existing = builder.existing(roots.get(0).unwrap())?;
        let local = builder.pid(local.clone())?;
        let external = builder.pid(external.clone())?;
        let port = builder.port(port.clone())?;
        let reference = builder.reference(reference.clone())?;
        let alias = builder.reference(alias.clone())?;
        let result = builder.tuple(&[existing, local, external, port, reference, alias])?;
        builder.select_result(result)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([0])).unwrap(),
    )
    .unwrap();
    let commit = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([stale]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap();
    assert_eq!(commit.constructed_objects, 5);
    assert_eq!(commit.constructed_words, 14);
    assert_eq!(commit.allocation_words, 7 + 4 + 3 + 4);
    assert_eq!(
        owner_projection_state(&owner).descriptor.cold_len,
        before.descriptor.cold_len + 2
    );
    let rewritten = commit.rewritten_existing_roots.as_ref().unwrap()[0];
    let identity = owner.root_scan_identity(&domain.lease).unwrap();
    owner
        .shallow_validate_root_word(&identity, rewritten)
        .unwrap();
    assert!(owner.shallow_validate_root_word(&identity, stale).is_err());

    let mut local_root = ExecutionWord::nil();
    let mut external_root = ExecutionWord::nil();
    assert!(
        owner
            .project_owner_tuple_element_into(commit.exported_root, 1, &mut local_root)
            .unwrap()
    );
    assert!(
        owner
            .project_owner_tuple_element_into(commit.exported_root, 2, &mut external_root)
            .unwrap()
    );
    assert_resident_pid(&owner, local_root, &local);
    assert_resident_pid(&owner, external_root, &external);
    let detached = owner
        .detach_fragment_root_batch_for_test(&domain.lease, &[external_root])
        .result
        .unwrap();
    let mut receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let imported = receiver
        .install_fragment_root_batch(
            &domain.lease,
            Box::new([]),
            detached.fragment,
            1,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    assert_eq!(imported.report.imported_allocation_words, 4);
    assert_resident_pid(&receiver, imported.exported_roots[0], &external);
    receiver.close();

    let callbacks = Cell::new(0_usize);
    for (root, expected) in [(local_root, &local), (external_root, &external)] {
        owner
            .with_term_ref(&domain.lease, root, |value| {
                assert_eq!(
                    value
                        .with_pid(|pid| {
                            callbacks.set(callbacks.get() + 1);
                            pid.clone()
                        })
                        .unwrap(),
                    Some(expected.clone())
                );
            })
            .unwrap();
    }
    for index in [3, 4, 5] {
        let mut root = ExecutionWord::nil();
        assert!(
            owner
                .project_owner_tuple_element_into(commit.exported_root, index, &mut root)
                .unwrap()
        );
        let before = callbacks.get();
        owner
            .with_term_ref(&domain.lease, root, |value| {
                assert_eq!(
                    value
                        .with_pid(|_| callbacks.set(callbacks.get() + 1))
                        .unwrap(),
                    None
                );
            })
            .unwrap();
        assert_eq!(callbacks.get(), before);
    }
    let before = callbacks.get();
    assert!(
        owner
            .with_term_ref(&domain.lease, stale, |_| callbacks.set(callbacks.get() + 1))
            .is_err()
    );
    assert_eq!(callbacks.get(), before);

    let foreign = Domain::new();
    let foreign_owner = RegionSetOwner::build_empty(&foreign.lease).unwrap();
    assert!(
        foreign_owner
            .with_term_ref(&foreign.lease, commit.exported_root, |_| callbacks
                .set(callbacks.get() + 1))
            .is_err()
    );
    assert_eq!(callbacks.get(), before);
    assert!(
        owner
            .with_term_ref(&foreign.lease, local_root, |_| callbacks
                .set(callbacks.get() + 1))
            .is_err()
    );
    assert_eq!(callbacks.get(), before);
    foreign_owner.close();
    owner.close();
}

#[test]
fn direct_identity_builders_preserve_otp_shapes_aliases_and_resource_identity() {
    let domain = Domain::new();
    assert!(domain.vm.mint_ref_words(&[]).is_err());
    assert!(domain.vm.mint_ref_words(&[1, 2, 3, 4, 5, 6]).is_err());
    assert!(domain.vm.mint_port(1_u64 << 60).is_err());
    let local_ref = domain.vm.mint_ref_words(&[1]).unwrap();
    let alias_ref = domain.vm.mint_pid_ref([17, 1 << 16, 0, 0x43, 0]).unwrap();
    let external_node = NodeName::parse("builder-identities@identity.test").unwrap();
    let external_atom = Atom::known(external_node.as_str());
    let external_creation = 67;
    let external_lease = ExternalNodeLease::acquire(external_node, external_creation);
    let external_ref = Ref::external_with_lease(
        erly_symbols::Ref::new(
            external_atom.clone(),
            external_creation,
            &[7, 11, 13, 17, 19],
        )
        .unwrap(),
        external_lease.clone(),
    );
    let local_port = domain.vm.mint_port((1_u64 << 60) - 1).unwrap();
    let external_port = Port::external_with_lease(
        erly_symbols::Port::new(external_atom, u64::MAX, external_creation),
        external_lease,
    );
    let local_pid = domain.vm.mint_pid(41, 7).unwrap();
    let (resource, close_calls, drops) = resource_fixture(None);
    let resource_survivor = resource.clone();

    let mut owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let stale = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
        let existing = builder.existing(roots.get(0).unwrap())?;
        let down = builder.atom(Atom::known("DOWN"))?;
        let process = builder.atom(Atom::known("process"))?;
        let reason = builder.atom(Atom::known("normal"))?;
        let local_ref = builder.reference(local_ref.clone())?;
        let alias_ref = builder.reference(alias_ref.clone())?;
        let external_ref = builder.reference(external_ref.clone())?;
        let local_port = builder.port(local_port.clone())?;
        let external_port = builder.port(external_port.clone())?;
        let pid = builder.pid(local_pid.clone())?;
        let resource = builder.resource(resource)?;
        let down = builder.tuple(&[down, local_ref, process, pid, reason])?;
        let port_message = builder.tuple(&[local_port, external_port, resource])?;
        let aliases = builder.tuple(&[alias_ref, alias_ref, external_ref])?;
        let result = builder.tuple(&[existing, down, port_message, aliases])?;
        builder.select_result(result)
    })
    .unwrap()
    .into_transfer()
    .restore()
    .prepare_same_vm_process_term_build(
        |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([0])).unwrap(),
    )
    .unwrap()
    .into_owner_transfer()
    .restore();
    let commit = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([stale]),
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 71,
                old_binary_words: 73,
            },
            plan,
        )
        .unwrap();
    assert_eq!(commit.constructed_words, 26);
    assert_eq!(commit.allocation_words, 19 + 3 + 4 + 6 + 4 + 3);
    assert_eq!(commit.replacement_young_binary_words, 71);
    assert_eq!(commit.replacement_old_binary_words, 73);
    let identity = owner.root_scan_identity(&domain.lease).unwrap();
    assert!(owner.shallow_validate_root_word(&identity, stale).is_err());
    owner
        .shallow_validate_root_word(
            &identity,
            commit.rewritten_existing_roots.as_ref().unwrap()[0],
        )
        .unwrap();

    let mut down = ExecutionWord::nil();
    let mut port_message = ExecutionWord::nil();
    let mut aliases = ExecutionWord::nil();
    assert!(
        owner
            .project_owner_tuple_element_into(commit.exported_root, 1, &mut down)
            .unwrap()
    );
    assert!(
        owner
            .project_owner_tuple_element_into(commit.exported_root, 2, &mut port_message)
            .unwrap()
    );
    assert!(
        owner
            .project_owner_tuple_element_into(commit.exported_root, 3, &mut aliases)
            .unwrap()
    );
    let mut built_local_ref = ExecutionWord::nil();
    let mut built_pid = ExecutionWord::nil();
    owner
        .project_owner_tuple_element_into(down, 1, &mut built_local_ref)
        .unwrap();
    owner
        .project_owner_tuple_element_into(down, 3, &mut built_pid)
        .unwrap();
    assert_resident_ref(&owner, built_local_ref, &local_ref);
    assert_resident_pid(&owner, built_pid, &local_pid);
    let mut built_local_port = ExecutionWord::nil();
    let mut built_external_port = ExecutionWord::nil();
    let mut built_resource = ExecutionWord::nil();
    owner
        .project_owner_tuple_element_into(port_message, 0, &mut built_local_port)
        .unwrap();
    owner
        .project_owner_tuple_element_into(port_message, 1, &mut built_external_port)
        .unwrap();
    owner
        .project_owner_tuple_element_into(port_message, 2, &mut built_resource)
        .unwrap();
    assert_resident_port(&owner, built_local_port, &local_port);
    assert_resident_port(&owner, built_external_port, &external_port);
    assert_resident_resource(&owner, built_resource, &resource_survivor);
    let mut alias_left = ExecutionWord::nil();
    let mut alias_right = ExecutionWord::nil();
    let mut built_external_ref = ExecutionWord::nil();
    owner
        .project_owner_tuple_element_into(aliases, 0, &mut alias_left)
        .unwrap();
    owner
        .project_owner_tuple_element_into(aliases, 1, &mut alias_right)
        .unwrap();
    owner
        .project_owner_tuple_element_into(aliases, 2, &mut built_external_ref)
        .unwrap();
    assert_eq!(alias_left, alias_right);
    assert_resident_ref(&owner, alias_left, &alias_ref);
    assert_resident_ref(&owner, built_external_ref, &external_ref);
    assert_eq!(close_calls.load(Ordering::SeqCst), 0);
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    let before_relocation = owner_projection_state(&owner);
    let relocated = owner
        .grow_stopped(
            Box::new([
                commit.rewritten_existing_roots.as_ref().unwrap()[0],
                commit.exported_root,
            ]),
            B5Growth {
                young_capacity: before_relocation.descriptor.young_capacity + 1,
                old_capacity: before_relocation.descriptor.old_capacity + 1,
                cold_capacity: before_relocation.descriptor.cold_capacity + 1,
            },
        )
        .ok()
        .expect("a built identity graph relocates with its complete roots");
    owner = relocated.owner;
    let relocated_result = relocated.roots[1];
    let mut relocated_message = ExecutionWord::nil();
    let mut relocated_resource = ExecutionWord::nil();
    owner
        .project_owner_tuple_element_into(relocated_result, 2, &mut relocated_message)
        .unwrap();
    owner
        .project_owner_tuple_element_into(relocated_message, 2, &mut relocated_resource)
        .unwrap();
    assert_resident_resource(&owner, relocated_resource, &resource_survivor);
    owner.close();
    assert_eq!(close_calls.load(Ordering::SeqCst), 0);
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    drop(resource_survivor);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

#[test]
fn direct_foreign_ref_and_port_rejection_preserves_owner_and_roots() {
    for family in [0, 1] {
        let domain = Domain::new();
        let foreign = Domain::new();
        let mut owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
        let root = owner
            .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
            .unwrap();
        let before = owner_projection_state(&owner);
        let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
            let existing = builder.existing(roots.get(0).unwrap())?;
            let identity = if family == 0 {
                builder.reference(foreign.vm.mint_ref_words(&[23]).unwrap())?
            } else {
                builder.port(foreign.vm.mint_port(29).unwrap())?
            };
            let result = builder.tuple(&[existing, identity])?;
            builder.select_result(result)
        })
        .unwrap()
        .prepare_same_vm_process_term_build(
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([0])).unwrap(),
        )
        .unwrap();
        assert_eq!(
            owner
                .install_prepared_term_build(
                    &domain.lease,
                    Box::new([root]),
                    RegionSetFragmentInstallVHeapBase::default(),
                    plan,
                )
                .unwrap_err(),
            if family == 0 {
                RegionSetTermBuildRejection::RefIdentity
            } else {
                RegionSetTermBuildRejection::PortIdentity
            }
        );
        assert_eq!(owner_projection_state(&owner), before);
        let identity = owner.root_scan_identity(&domain.lease).unwrap();
        owner.shallow_validate_root_word(&identity, root).unwrap();
        owner.close();
    }
}

#[test]
fn direct_foreign_pid_build_rejection_preserves_owner_and_roots() {
    let domain = Domain::new();
    let foreign = Domain::new();
    let mut owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let root = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let before = owner_projection_state(&owner);

    let foreign_plan = PreparedTermBuildPlan::build(1, |builder, roots| {
        let existing = builder.existing(roots.get(0).unwrap())?;
        let pid = builder.pid(foreign.vm.mint_pid(43, 11).unwrap())?;
        let result = builder.tuple(&[existing, pid])?;
        builder.select_result(result)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([0])).unwrap(),
    )
    .unwrap();
    assert_eq!(
        owner
            .install_prepared_term_build(
                &domain.lease,
                Box::new([root]),
                RegionSetFragmentInstallVHeapBase::default(),
                foreign_plan,
            )
            .unwrap_err(),
        RegionSetTermBuildRejection::PidIdentity
    );
    assert_eq!(owner_projection_state(&owner), before);
    let identity = owner.root_scan_identity(&domain.lease).unwrap();
    owner.shallow_validate_root_word(&identity, root).unwrap();
    owner.close();
}

#[test]
fn socket_message_iov_prefix_counts_empty_cells_and_checks_only_immediate_tail() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let nil = builder.nil()?;
        let empty = builder.binary(OwnedBinaryBytes::from_vec(Vec::new()))?;
        let byte = builder.binary(OwnedBinaryBytes::from_vec(vec![b'x']))?;
        let bad = builder.atom(Atom::known("bad"))?;
        let partial =
            builder.bitstring(OwnedBitstringBytes::try_from_vec(vec![0x80], 1).unwrap())?;

        let proper_tail = builder.cons(byte, nil)?;
        let proper = builder.cons(empty, proper_tail)?;
        let proper_map = builder.ordered_atom_map(&[(Atom::known("iov"), proper)])?;

        let unread_bad_tail = builder.cons(bad, nil)?;
        let capped_tail = builder.cons(empty, unread_bad_tail)?;
        let capped = builder.cons(byte, capped_tail)?;
        let capped_map = builder.ordered_atom_map(&[(Atom::known("iov"), capped)])?;

        let improper_tail = builder.cons(empty, bad)?;
        let improper = builder.cons(byte, improper_tail)?;
        let improper_map = builder.ordered_atom_map(&[(Atom::known("iov"), improper)])?;

        let nonbinary = builder.cons(bad, nil)?;
        let nonbinary_map = builder.ordered_atom_map(&[(Atom::known("iov"), nonbinary)])?;

        let nonwhole = builder.cons(partial, nil)?;
        let nonwhole_map = builder.ordered_atom_map(&[(Atom::known("iov"), nonwhole)])?;

        let cases = builder.tuple(&[
            proper_map,
            capped_map,
            improper_map,
            nonbinary_map,
            nonwhole_map,
        ])?;
        builder.select_result(cases)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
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
    let inspect = |index, max_cells| {
        owner
            .with_owner_term_ref(commit.exported_root, |cases| {
                cases.with_tuple_element(index, |message| {
                    message.socket_message_iov_prefix(max_cells)
                })
            })
            .unwrap()
            .unwrap()
            .unwrap()
            .unwrap()
    };

    assert_eq!(
        inspect(0, 1),
        LexicalSocketField::Value(LexicalSocketIovPrefix {
            chunks: Vec::new(),
            byte_len: 0,
            has_tail: true,
        })
    );
    assert_eq!(
        inspect(0, 2),
        LexicalSocketField::Value(LexicalSocketIovPrefix {
            chunks: vec![vec![b'x']],
            byte_len: 1,
            has_tail: false,
        })
    );
    assert_eq!(
        inspect(1, 2),
        LexicalSocketField::Value(LexicalSocketIovPrefix {
            chunks: vec![vec![b'x']],
            byte_len: 1,
            has_tail: true,
        })
    );
    for (index, max_cells) in [(1, 3), (2, 2), (3, 1), (4, 1)] {
        assert_eq!(inspect(index, max_cells), LexicalSocketField::Invalid);
    }
    owner.close();
}

#[test]
fn direct_ordered_atom_map_links_rewritten_aliases_and_rejects_faults_atomically() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let original_cold_len = LiveB5Source::open(&owner).unwrap().descriptor.cold_len;
    let existing = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
        let addr = builder.small(17)?;
        let existing = builder.existing(roots.get(0).unwrap())?;
        let protocol = builder.atom(Atom::known("tcp"))?;
        let address_info = builder.ordered_atom_map(&[
            (Atom::known("addr"), addr),
            (Atom::known("family"), existing),
            (Atom::known("protocol"), protocol),
        ])?;
        let aliases = builder.tuple(&[address_info, address_info])?;
        builder.select_result(aliases)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([0])).unwrap(),
    )
    .unwrap();
    let commit = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([existing]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap();
    assert_eq!(commit.constructed_objects, 2);
    assert_eq!(commit.constructed_words, 13);
    let source = LiveB5Source::open(&owner).unwrap();
    assert_eq!(source.descriptor.cold_len, original_cold_len);
    owner
        .with_owner_term_ref(commit.exported_root, |aliases| {
            let equal = aliases
                .with_tuple_element(0, |left| {
                    aliases
                        .with_tuple_element(1, |right| left.exact_equal(&right).unwrap())
                        .unwrap()
                        .unwrap()
                })
                .unwrap()
                .unwrap();
            assert!(equal);
            aliases
                .with_tuple_element(0, |map| {
                    let mut pairs = Vec::new();
                    assert_eq!(
                        map.visit_map_entries(|key, value| {
                            pairs.push((key.execution_word(), value.execution_word()));
                            true
                        })
                        .unwrap(),
                        Some(3)
                    );
                    for (index, name) in ["addr", "family", "protocol"].into_iter().enumerate() {
                        assert_eq!(
                            pairs[index].0.decode().unwrap(),
                            DecodedExecutionWord::Atom(
                                atom_registry::intern_atom(&Atom::known(name)).index()
                            )
                        );
                    }
                    assert_eq!(
                        pairs[0].1.decode().unwrap(),
                        DecodedExecutionWord::Small(17)
                    );
                    assert_eq!(
                        pairs[1].1,
                        commit.rewritten_existing_roots.as_ref().unwrap()[0]
                    );
                })
                .unwrap()
                .unwrap();
        })
        .unwrap();

    let before = owner_projection_state(&owner);
    for keys in [["family", "family"], ["protocol", "addr"]] {
        let rejection = match PreparedTermBuildPlan::build(0, |builder, roots| {
            assert!(roots.is_empty());
            let left = builder.small(1)?;
            let right = builder.small(2)?;
            let map = builder
                .ordered_atom_map(&[(Atom::known(keys[0]), left), (Atom::known(keys[1]), right)])?;
            builder.select_result(map)
        }) {
            Ok(_) => panic!("noncanonical atom keys must reject"),
            Err(rejection) => rejection,
        };
        assert_eq!(rejection, RegionSetTermBuildRejection::FlatMapKeyOrder);
        assert_eq!(owner_projection_state(&owner), before);
    }

    arm_exact_box_overcapacity_fault();
    let rejection = match PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let addr = builder.small(1)?;
        let family = builder.atom(Atom::known("inet"))?;
        let map = builder
            .ordered_atom_map(&[(Atom::known("addr"), addr), (Atom::known("family"), family)])?;
        builder.select_result(map)
    }) {
        Ok(_) => panic!("the injected exact-plan allocation must reject"),
        Err(rejection) => rejection,
    };
    assert_eq!(rejection, RegionSetTermBuildRejection::Allocation);
    assert_eq!(owner_projection_state(&owner), before);
    owner.close();
}

/// Pinned OTP 29.0.5 `maps:from_list/1` keeps exact integer and float
/// keys distinct, orders every integer before every float, orders `-0.0`
/// before `+0.0`, and lets the last exact duplicate win. The default
/// `Term::map_from_pairs` oracle pins the same vector in `term.rs`; this
/// selected build-plan test runs through the shared exact semantic kernel.
#[test]
fn canonical_map_orders_exact_numeric_keys_and_collapses_last_duplicate() {
    let budget =
        CanonicalMapBuildBudget::new(8, 64, 1_000_000, MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES);
    let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let atom_b = builder.atom(Atom::known("b"))?;
        let atom_a = builder.atom(Atom::known("a"))?;
        let integer = builder.small(1)?;
        let float = builder.float(1.0)?;
        let negative_zero = builder.float(-0.0)?;
        let positive_zero = builder.float(0.0)?;
        let first = builder.small(10)?;
        let float_value = builder.small(20)?;
        let integer_value = builder.small(30)?;
        let atom_a_value = builder.small(40)?;
        let last = builder.small(50)?;
        let positive_zero_value = builder.small(60)?;
        let negative_zero_value = builder.small(70)?;
        let map = builder.canonical_map(
            &[
                (atom_b, first),
                (float, float_value),
                (integer, integer_value),
                (atom_a, atom_a_value),
                (atom_b, last),
                (positive_zero, positive_zero_value),
                (negative_zero, negative_zero_value),
            ],
            budget,
        )?;
        builder.select_result(map)
    })
    .unwrap();

    let TermBuildValue::Node(map_node) = semantic_graph(&plan).values[semantic_graph(&plan).root]
    else {
        panic!("the selected result must be the canonical map node");
    };
    let TermBuildNode::FlatMap {
        pair_count,
        children,
    } = &semantic_graph(&plan).nodes[map_node]
    else {
        panic!("the canonical map must retain the flat-map descriptor family");
    };
    assert_eq!(*pair_count, 6);
    let key_kinds: Vec<_> = children
        .iter()
        .step_by(2)
        .map(|value| match &semantic_graph(&plan).values[*value] {
            TermBuildValue::Small(value) => format!("small:{value}"),
            TermBuildValue::Atom(atom) => format!("atom:{}", atom.as_str()),
            TermBuildValue::Node(node) => match semantic_graph(&plan).nodes[*node] {
                TermBuildNode::Float { bits } => format!("float:{bits:016x}"),
                _ => "node".to_owned(),
            },
            _ => "other".to_owned(),
        })
        .collect();
    assert_eq!(
        key_kinds,
        [
            "small:1".to_owned(),
            format!("float:{:016x}", (-0.0_f64).to_bits()),
            format!("float:{:016x}", 0.0_f64.to_bits()),
            format!("float:{:016x}", 1.0_f64.to_bits()),
            "atom:a".to_owned(),
            "atom:b".to_owned(),
        ]
    );
    assert!(matches!(
        semantic_graph(&plan).values[children[11]],
        TermBuildValue::Small(50)
    ));

    let pair_limit = match PreparedTermBuildPlan::build(0, |builder, _roots| {
        let left = builder.small(1)?;
        let right = builder.small(2)?;
        let value = builder.nil()?;
        let _ = builder.canonical_map(
            &[(left, value), (right, value)],
            CanonicalMapBuildBudget::new(1, 8, 1024, 1024),
        )?;
        Ok(())
    }) {
        Ok(_) => panic!("the pair budget must reject before plan publication"),
        Err(rejection) => rejection,
    };
    assert_eq!(pair_limit, RegionSetTermBuildRejection::Capacity);

    let compare_limit = match PreparedTermBuildPlan::build(0, |builder, _roots| {
        let left = builder.small(1)?;
        let right = builder.small(2)?;
        let value = builder.nil()?;
        let _ = builder.canonical_map(
            &[(left, value), (right, value)],
            CanonicalMapBuildBudget::new(2, 0, 1024, 1024),
        )?;
        Ok(())
    }) {
        Ok(_) => panic!("the comparison budget must reject before plan publication"),
        Err(rejection) => rejection,
    };
    assert_eq!(compare_limit, RegionSetTermBuildRejection::Capacity);

    let semantic_work_limit = match PreparedTermBuildPlan::build(0, |builder, _roots| {
        let left = builder.binary(OwnedBinaryBytes::from_vec(vec![0; 32]))?;
        let right = builder.binary(OwnedBinaryBytes::from_vec(vec![1; 32]))?;
        let value = builder.nil()?;
        let _ = builder.canonical_map(
            &[(left, value), (right, value)],
            CanonicalMapBuildBudget::new(2, 8, 8, 1024),
        )?;
        Ok(())
    }) {
        Ok(_) => panic!("the semantic-work budget must reject before plan publication"),
        Err(rejection) => rejection,
    };
    assert_eq!(semantic_work_limit, RegionSetTermBuildRejection::Capacity);
}

/// 15 distinct 30-byte keys need about 500 units of source census, so a
/// million-unit budget must admit them: one comparison inspects two keys, not
/// the whole map twice over.
#[test]
fn canonical_map_budget_charges_comparisons_by_key_not_by_map() {
    let budget = CanonicalMapBuildBudget::new(15, 128, 1_000_000, 1 << 20);
    let _plan = PreparedTermBuildPlan::build(0, |builder, _roots| {
        let value = builder.nil()?;
        let mut pairs = Vec::new();
        for key in 0..15u8 {
            pairs.push((
                builder.binary(OwnedBinaryBytes::from_vec(vec![key; 30]))?,
                value,
            ));
        }
        let map = builder.canonical_map(&pairs, budget)?;
        builder.select_result(map)
    })
    .expect("a small map must fit a million-unit semantic budget");

    let bytes: Vec<Vec<u8>> = (0..15u8).map(|key| vec![key; 30]).collect();
    let mut session = SelectedTermBuildSession::new();
    for key in &bytes {
        session
            .apply_bounded(SelectedTermBuildStep::Binary(key), 1_000)
            .unwrap();
        session
            .apply_bounded(SelectedTermBuildStep::Nil, 1_000)
            .unwrap();
    }
    while let SelectedTermBuildProgress::Pending { .. } = session
        .apply_bounded(
            SelectedTermBuildStep::Map {
                pair_count: 15,
                budget,
            },
            64,
        )
        .expect("the yielding builder must admit the same map")
    {}
}

#[test]
fn selected_term_build_session_yields_inside_canonical_map_comparisons() {
    let budget =
        CanonicalMapBuildBudget::new(8, 64, 1_000_000, MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES);
    let atom_b = Atom::known("b");
    let atom_a = Atom::known("a");
    let mut session = SelectedTermBuildSession::new();
    for step in [
        SelectedTermBuildStep::Atom(&atom_b),
        SelectedTermBuildStep::Small(10),
        SelectedTermBuildStep::Float(1.0),
        SelectedTermBuildStep::Small(20),
        SelectedTermBuildStep::Small(1),
        SelectedTermBuildStep::Small(30),
        SelectedTermBuildStep::Atom(&atom_a),
        SelectedTermBuildStep::Small(40),
        SelectedTermBuildStep::Atom(&atom_b),
        SelectedTermBuildStep::Small(50),
        SelectedTermBuildStep::Float(0.0),
        SelectedTermBuildStep::Small(60),
        SelectedTermBuildStep::Float(-0.0),
        SelectedTermBuildStep::Small(70),
    ] {
        assert!(matches!(
            session.apply_bounded(step, 3).unwrap(),
            SelectedTermBuildProgress::Complete { .. }
        ));
    }
    let mut paused_inside_comparison = false;
    loop {
        match session
            .apply_bounded(
                SelectedTermBuildStep::Map {
                    pair_count: 7,
                    budget,
                },
                3,
            )
            .unwrap()
        {
            SelectedTermBuildProgress::Pending { work } => {
                assert!((1..=3).contains(&work));
                paused_inside_comparison |= matches!(
                    session.pending.as_ref(),
                    Some(SelectedTermBuildPending::MapSort(
                        SelectedTermBuildMapSort {
                            phase: SelectedTermBuildMapPhase::Merge { .. }
                                | SelectedTermBuildMapPhase::Dedup { .. },
                            ..
                        }
                    ))
                );
            }
            SelectedTermBuildProgress::Complete { work } => {
                assert!((1..=3).contains(&work));
                break;
            }
        }
    }
    assert!(paused_inside_comparison);
    let plan = session.finish().unwrap();
    let TermBuildValue::Node(map_node) = semantic_graph(&plan).values[semantic_graph(&plan).root]
    else {
        panic!("selected plan must hold a canonical map");
    };
    let TermBuildNode::FlatMap {
        pair_count,
        children,
    } = &semantic_graph(&plan).nodes[map_node]
    else {
        panic!("selected plan must hold a flat map");
    };
    assert_eq!(*pair_count, 6);
    assert!(matches!(
        semantic_graph(&plan).values[children[11]],
        TermBuildValue::Small(50)
    ));
}

#[test]
fn selected_term_build_session_yields_inside_nested_map_source_census() {
    let mut session = SelectedTermBuildSession::new();
    for value in 0..128 {
        session
            .apply_bounded(SelectedTermBuildStep::Small(value), 7)
            .unwrap();
    }
    while matches!(
        session
            .apply_bounded(SelectedTermBuildStep::Tuple(128), 7)
            .unwrap(),
        SelectedTermBuildProgress::Pending { .. }
    ) {}
    for step in [
        SelectedTermBuildStep::Small(1),
        SelectedTermBuildStep::Small(0),
        SelectedTermBuildStep::Small(2),
    ] {
        session.apply_bounded(step, 7).unwrap();
    }
    let budget =
        CanonicalMapBuildBudget::new(2, 8, 1_000_000, MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES);
    let mut census_yields = 0;
    loop {
        let progress = session
            .apply_bounded(
                SelectedTermBuildStep::Map {
                    pair_count: 2,
                    budget,
                },
                7,
            )
            .unwrap();
        match progress {
            SelectedTermBuildProgress::Pending { work } => {
                assert!((1..=7).contains(&work));
                census_yields += usize::from(matches!(
                    session.pending.as_ref(),
                    Some(SelectedTermBuildPending::MapCensus(_))
                ));
            }
            SelectedTermBuildProgress::Complete { work } => {
                assert!((1..=7).contains(&work));
                break;
            }
        }
    }
    assert!(census_yields > 1);
    assert!(session.finish().is_ok());
}

#[test]
fn selected_map_census_preserves_unreachable_builder_value_budget() {
    let budget = CanonicalMapBuildBudget::new(1, 1, 50, 1024);
    let direct = PreparedTermBuildPlan::build(0, |builder, _roots| {
        for value in 0..100 {
            builder.small(value)?;
        }
        let key = builder.small(1)?;
        let value = builder.small(2)?;
        let map = builder.canonical_map(&[(key, value)], budget)?;
        builder.select_result(map)
    });
    assert_eq!(direct.err(), Some(RegionSetTermBuildRejection::Capacity));

    let mut session = SelectedTermBuildSession::new();
    for value in 0..100 {
        session
            .apply_bounded(SelectedTermBuildStep::Small(value), 7)
            .unwrap();
    }
    session
        .apply_bounded(SelectedTermBuildStep::Small(1), 7)
        .unwrap();
    session
        .apply_bounded(SelectedTermBuildStep::Small(2), 7)
        .unwrap();
    let rejection = match session.apply_bounded(
        SelectedTermBuildStep::Map {
            pair_count: 1,
            budget,
        },
        7,
    ) {
        Ok(_) => panic!("the selected census must retain the direct budget"),
        Err(rejection) => rejection,
    };
    assert_eq!(rejection, RegionSetTermBuildRejection::Capacity);
}

#[test]
fn destination_ordered_root_map_seals_exact_order_and_conserves_builder_on_allocation_fault() {
    let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let first_key = builder.small(1)?;
        let first_value = builder.atom(Atom::known("a"))?;
        let second_key = builder.float(1.0)?;
        let second_value = builder.atom(Atom::known("b"))?;
        let map = builder.canonical_map_from_destination_ordered_roots(&[
            (first_key, first_value),
            (second_key, second_value),
        ])?;
        builder.select_result(map)
    })
    .unwrap();
    let TermBuildValue::Node(map_node) = semantic_graph(&plan).values[semantic_graph(&plan).root]
    else {
        panic!("the selected result must be the destination-ordered map")
    };
    let TermBuildNode::FlatMap {
        pair_count,
        children,
    } = &semantic_graph(&plan).nodes[map_node]
    else {
        panic!("the selected result must use the flat-map descriptor")
    };
    assert_eq!(*pair_count, 2);
    assert!(matches!(
        semantic_graph(&plan).values[children[0]],
        TermBuildValue::Small(1)
    ));
    assert!(matches!(
        semantic_graph(&plan).values[children[1]],
        TermBuildValue::Atom(ref atom) if atom.as_str() == "a"
    ));

    arm_exact_box_overcapacity_fault();
    let rejection = match PreparedTermBuildPlan::build(0, |builder, _roots| {
        let key = builder.small(1)?;
        let value = builder.nil()?;
        let _ = builder.canonical_map_from_destination_ordered_roots(&[(key, value)])?;
        Ok(())
    }) {
        Ok(_) => panic!("injected exact-box allocation rejection must escape"),
        Err(rejection) => rejection,
    };
    assert_eq!(rejection, RegionSetTermBuildRejection::Allocation);
}

#[test]
fn finite_float_plan_installs_exact_bits_and_rejects_nonfinite_inputs() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let expected = [-0.0_f64, 0.0_f64, 1.5_f64];
    let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let fields = [
            builder.float(expected[0])?,
            builder.float(expected[1])?,
            builder.float(expected[2])?,
        ];
        let tuple = builder.tuple(&fields)?;
        builder.select_result(tuple)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_atom| -> Result<AtomIndex, core::convert::Infallible> {
            unreachable!("the float-only plan contains no atoms")
        },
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
        .with_owner_term_ref(commit.exported_root, |tuple| {
            for (index, expected) in expected.into_iter().enumerate() {
                tuple
                    .with_tuple_element(index, |field| {
                        assert!(matches!(
                            field.word.decode().unwrap(),
                            DecodedExecutionWord::Direct(_)
                        ));
                        assert_eq!(
                            field.exact_f64().unwrap().unwrap().to_bits(),
                            expected.to_bits()
                        );
                    })
                    .unwrap()
                    .unwrap();
            }
        })
        .unwrap();

    for nonfinite in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let rejection = match PreparedTermBuildPlan::build(0, |builder, _roots| {
            let value = builder.float(nonfinite)?;
            builder.select_result(value)
        }) {
            Ok(_) => panic!("a nonfinite BEAM float must reject before publication"),
            Err(rejection) => rejection,
        };
        assert_eq!(rejection, RegionSetTermBuildRejection::Capacity);
    }
    owner.close();
}

#[test]
fn bounded_structural_len_matches_legacy_dynamic_cost_shapes() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    assert!(ResidentBinaryLeaseDescriptor::try_active_writable(257).is_ok());
    let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let binary = builder.binary(OwnedBinaryBytes::from_vec(vec![0x5a; 7]))?;
        let tuple_fields = [builder.nil()?; 5];
        let tuple = builder.tuple(&tuple_fields)?;
        let map_key = builder.small(1)?;
        let map_value = builder.small(2)?;
        let map = builder.singleton_map(map_key, map_value)?;
        let nil = builder.nil()?;
        let proper_head_three = builder.small(3)?;
        let proper_tail = builder.cons(proper_head_three, nil)?;
        let proper_head_two = builder.small(2)?;
        let proper_middle = builder.cons(proper_head_two, proper_tail)?;
        let proper_head_one = builder.small(1)?;
        let proper = builder.cons(proper_head_one, proper_middle)?;
        let improper_tail = builder.small(99)?;
        let improper_head_three = builder.small(3)?;
        let improper_last = builder.cons(improper_head_three, improper_tail)?;
        let improper_head_two = builder.small(2)?;
        let improper_middle = builder.cons(improper_head_two, improper_last)?;
        let improper_head_one = builder.small(1)?;
        let improper = builder.cons(improper_head_one, improper_middle)?;
        let partial = builder.bitstring(
            OwnedBitstringBytes::try_from_vec(vec![0xa0], 4)
                .expect("four significant bits form a bitstring"),
        )?;
        let scalar = builder.small(42)?;
        let result =
            builder.tuple(&[binary, tuple, map, proper, improper, partial, scalar, nil])?;
        builder.select_result(result)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let root = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap()
        .exported_root;

    owner
        .with_owner_term_ref(root, |outer| {
            assert_eq!(outer.bounded_structural_len(160_000).unwrap(), 8);
            for (index, expected) in [7, 5, 1, 3, 3, 1, 1, 1].into_iter().enumerate() {
                outer
                    .with_tuple_element(index, |value| {
                        assert_eq!(value.bounded_structural_len(160_000).unwrap(), expected);
                    })
                    .unwrap()
                    .unwrap();
            }
            outer
                .with_tuple_element(0, |binary| {
                    assert_eq!(binary.binary_len().unwrap(), Some(7));
                    let mut window = [0xa5; 3];
                    assert!(binary.copy_binary_window(2, &mut window).unwrap());
                    assert_eq!(window, [0x5a; 3]);

                    let mut rejected = [0xa5; 3];
                    assert!(!binary.copy_binary_window(6, &mut rejected).unwrap());
                    assert_eq!(rejected, [0xa5; 3]);
                })
                .unwrap()
                .unwrap();
            for index in [5, 6] {
                outer
                    .with_tuple_element(index, |not_binary| {
                        assert_eq!(not_binary.binary_len().unwrap(), None);
                        let mut rejected = [0xa5; 1];
                        assert!(!not_binary.copy_binary_window(0, &mut rejected).unwrap());
                        assert_eq!(rejected, [0xa5; 1]);
                    })
                    .unwrap()
                    .unwrap();
            }
            for index in [3, 4] {
                outer
                    .with_tuple_element(index, |value| {
                        assert_eq!(value.bounded_structural_len(2).unwrap(), 2);
                        assert_eq!(value.bounded_structural_len(0).unwrap(), 0);
                    })
                    .unwrap()
                    .unwrap();
            }
        })
        .unwrap();
    owner.close();

    let pairs = (0..40).map(|key| (key, key + 10)).collect::<Vec<_>>();
    let mut hamt_owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let mut roots = Vec::new();
    let map_index = super::map_semantic::append_canonical_direct_map(
        &mut hamt_owner,
        &domain,
        &mut roots,
        &pairs,
    );
    hamt_owner
        .with_owner_term_ref(roots[map_index], |map| {
            assert_eq!(map.bounded_structural_len(160_000).unwrap(), 40);
        })
        .unwrap();
    hamt_owner.close();
}

#[test]
fn copied_large_flat_map_uses_canonical_key_routes_and_repeated_edges() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let store = PersistentMapStore::from_hamt_pairs_last_wins(
        domain.vm.clone(),
        (1..=64)
            .map(|i| {
                let (key, _) = fragments.tuple_root(&[i]);
                (key, persistent_small(i))
            })
            .collect(),
    )
    .unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let mut pairs = Vec::new();
        for i in 1..=64 {
            let element = builder.small(i)?;
            let key = builder.tuple(&[element])?;
            // The same original tuple is both key and value. A flat copy
            // counts both incoming edges, despite the observer's size memo.
            pairs.push((key, key));
        }
        let map = builder.canonical_map_from_destination_ordered_roots(&pairs)?;
        builder.select_result(map)
    })
    .unwrap()
    .prepare_same_vm_process_term_build_with_transient_pins(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        0,
        0,
    )
    .unwrap();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let built = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap();
    let actual = owner
        .with_term_ref(&domain.lease, built.exported_root, |value| {
            let mut repeated_edges = true;
            assert_eq!(
                value
                    .visit_map_entries(|key, map_value| {
                        repeated_edges &= key.execution_word() == map_value.execution_word();
                        true
                    })
                    .unwrap(),
                Some(64)
            );
            assert!(repeated_edges);
            value.flat_copy_words()
        })
        .unwrap()
        .unwrap();
    assert_eq!(
        actual,
        store.flat_copy_hamt_words(std::iter::empty()).unwrap() + 4 * 64
    );
    owner.close();
}

/// A message holding identity records copies each occurrence into its own cold
/// descriptor in the receiver, at the flat size OTP counts, with no Fragment.
#[test]
fn lexical_peer_message_copy_materializes_identity_records_per_occurrence() {
    let domain = Domain::new();
    let pid = domain.vm.mint_pid(0, 0).unwrap();
    let reference = domain.vm.mint_ref_words(&[17]).unwrap();
    let build_receiver = || {
        let mut young = FreshDirectInput::empty();
        young.capacity = 64;
        let owner = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young,
                old: FreshDirectInput::empty(),
                resident_descriptors: Box::new([]),
                descriptor_capacity: 16,
            },
        )
        .unwrap();
        // Exercise the fitting copy after a real stopped growth enlarges both
        // the direct buffer and the already backed typed cold vector.
        owner
            .grow_stopped_inner(
                Some(&domain.lease),
                Box::new([]),
                B5Growth {
                    young_capacity: 128,
                    old_capacity: 0,
                    cold_capacity: 32,
                },
                RelocationFaultSelector::default(),
            )
            .unwrap_or_else(|failure| panic!("growth: {:?}", failure.rejection))
            .owner
    };
    // (shape, identity records the shape holds)
    let mut records_by_shape = Vec::new();
    for shape in 0..8 {
        let mut sender = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let (pid, reference) = (pid.clone(), reference.clone());
        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let value = match shape {
                0 => builder.pid(pid.clone())?,
                1 => builder.reference(reference.clone())?,
                2 => {
                    let p = builder.pid(pid.clone())?;
                    builder.tuple(&[p, p])?
                }
                3 => {
                    let p = builder.pid(pid.clone())?;
                    let r = builder.reference(reference.clone())?;
                    builder.tuple(&[p, r, r])?
                }
                5 => {
                    let f = builder.float(1.5)?;
                    builder.tuple(&[f, f])?
                }
                6 => {
                    let big = builder.integer_from_magnitude(false, &[0, 0, 1])?;
                    let nil = builder.nil()?;
                    let tail = builder.cons(big, nil)?;
                    builder.cons(big, tail)?
                }
                7 => {
                    let f = builder.float(-0.25)?;
                    let big = builder.integer_from_magnitude(true, &[7, 9])?;
                    let p = builder.pid(pid.clone())?;
                    builder.tuple(&[f, big, p])?
                }
                _ => {
                    let p = builder.pid(pid.clone())?;
                    let r = builder.reference(reference.clone())?;
                    let inner = builder.tuple(&[r, p])?;
                    let tail = builder.nil()?;
                    let list = builder.cons(inner, tail)?;
                    builder.cons(p, list)?
                }
            };
            builder.select_result(value)
        })
        .unwrap()
        .prepare_same_vm_process_term_build_with_transient_pins(
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            0,
            0,
        )
        .unwrap();
        let base = RegionSetFragmentInstallVHeapBase::default();
        let root = sender
            .install_prepared_term_build(&domain.lease, Box::new([]), base, plan)
            .unwrap()
            .exported_root;
        let flat = sender
            .with_term_ref(&domain.lease, root, |term| term.flat_copy_words())
            .unwrap()
            .unwrap();
        let source_before = owner_projection_state(&sender);
        for allocation in [None, Some(RegionSetIncomingMessageAllocation::new(64))] {
            let mut receiver = build_receiver();
            let cold_before = receiver.occupied_cold_record_words();
            let commit = receiver
                .with_prepared_resident_message_copy(
                    &sender,
                    &domain.lease,
                    &[root],
                    base,
                    allocation,
                    |loan| {
                        loan.unwrap_or_else(|| {
                            panic!("shape {shape} allocation {allocation:?} copies directly")
                        })
                        .commit()
                        .unwrap()
                    },
                )
                .unwrap();
            assert_eq!(
                commit.allocation_words as u64, flat,
                "OTP flat size, shape {shape}"
            );
            let occurrences = 0;
            assert_eq!(
                receiver.occupied_cold_record_words() - cold_before,
                occurrences * size_of::<physical::ColdRecord>().div_ceil(BEAM_WORD_BYTES),
                "physical payload seats, shape {shape}",
            );
            records_by_shape.push((shape, receiver.occupied_cold_record_words() - cold_before));
            assert_eq!(owner_projection_state(&sender), source_before);
            receiver.close();
        }
        sender.close();
    }
    // Internal PID and ordinary Ref occurrences allocate no cold records.
    let words = |shape: i32| {
        records_by_shape
            .iter()
            .find(|(candidate, _)| *candidate == shape)
            .unwrap()
            .1
    };
    assert_eq!(
        (words(0), words(1), words(2), words(3), words(4)),
        (0, 0, 0, 0, 0)
    );
    // Floats and bignums use direct words without cold seats.
    assert_eq!((words(5), words(6), words(7)), (0, 0, 0));
}

/// A message holding inline binaries copies them straight into the receiver,
/// one object per occurrence, with their bytes intact. A binary larger than the
/// inline limit keeps the detached path.
#[test]
fn lexical_peer_message_copy_carries_inline_binaries() {
    let domain = Domain::new();
    let payloads: [Vec<u8>; 3] = [b"abc".to_vec(), (0..64u8).collect(), Vec::new()];
    for (shape, payload) in payloads.iter().enumerate() {
        let mut young = FreshDirectInput::empty();
        young.capacity = 64;
        let mut receiver = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young,
                old: FreshDirectInput::empty(),
                resident_descriptors: Box::new([]),
                descriptor_capacity: 0,
            },
        )
        .unwrap();
        let mut sender = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let bin = builder.binary(OwnedBinaryBytes::from_vec(payload.clone()))?;
            let value = builder.tuple(&[bin, bin])?;
            builder.select_result(value)
        })
        .unwrap()
        .prepare_same_vm_process_term_build_with_transient_pins(
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            0,
            0,
        )
        .unwrap();
        let base = RegionSetFragmentInstallVHeapBase::default();
        let root = sender
            .install_prepared_term_build(&domain.lease, Box::new([]), base, plan)
            .unwrap()
            .exported_root;
        let copied_words = sender
            .with_term_ref(&domain.lease, root, |term| term.flat_copy_words())
            .unwrap()
            .unwrap();
        let mut commit = receiver
            .with_prepared_resident_message_copy(
                &sender,
                &domain.lease,
                &[root],
                base,
                None,
                |loan| {
                    loan.unwrap_or_else(|| panic!("binary shape {shape} copies directly"))
                        .commit()
                        .unwrap()
                },
            )
            .unwrap_or_else(|error| panic!("shape {shape}: {error:?}"));
        // The tuple, then each binary as OTP's heap binary: header, bit size and
        // payload machine words. The detached import accounts the same words.
        let binary_words = 2 + (payload.len() * 8).div_ceil(64);
        assert_eq!(
            commit.allocation_words,
            3 + 2 * binary_words,
            "shape {shape}"
        );
        assert_eq!(
            commit.allocation_words as u64, copied_words,
            "shape {shape}"
        );
        let output = commit.take_cohort_outputs().unwrap()[0];
        for element in 0..2 {
            let mut field = ExecutionWord::nil();
            assert!(
                receiver
                    .project_owner_tuple_element_into(output, element, &mut field)
                    .unwrap()
            );
            let bytes = receiver
                .with_term_ref(&domain.lease, field, |term| term.as_binary_bytes())
                .unwrap()
                .unwrap()
                .unwrap();
            assert_eq!(&bytes, payload, "shape {shape} element {element}");
        }
        sender.close();
        receiver.close();
    }
}

#[test]
fn lexical_peer_message_copy_reuses_flat_map_word_receipt() {
    let domain = Domain::new();
    let mut sender = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let key = builder.small(1)?;
        let field = builder.small(7)?;
        let value = builder.tuple(&[field])?;
        let map = builder.singleton_map(key, value)?;
        builder.select_result(map)
    })
    .unwrap()
    .prepare_same_vm_process_term_build_with_transient_pins(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        0,
        0,
    )
    .unwrap();
    let base = RegionSetFragmentInstallVHeapBase::default();
    let root = sender
        .install_prepared_term_build(&domain.lease, Box::new([]), base, plan)
        .unwrap()
        .exported_root;
    let copied_words = sender
        .with_term_ref(&domain.lease, root, |term| term.flat_copy_words())
        .unwrap()
        .unwrap();
    let mut young = FreshDirectInput::empty();
    young.capacity = 64;
    let mut receiver = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young,
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            descriptor_capacity: 8,
        },
    )
    .unwrap();
    let commit = receiver
        .with_prepared_resident_message_copy(&sender, &domain.lease, &[root], base, None, |loan| {
            loan.expect("canonical nonempty flat map copies directly")
                .commit()
                .unwrap()
        })
        .unwrap();
    assert_eq!(commit.allocation_words as u64, copied_words);
    assert_eq!(commit.allocation_words, 8);
    sender.close();
    receiver.close();
}

#[test]
fn lexical_peer_message_copy_routes_large_flat_map_placement() {
    let domain = Domain::new();
    let mut sender = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let mut pairs = Vec::new();
        for i in 1..=33 {
            let key = builder.small(i)?;
            let value = builder.small(i + 100)?;
            pairs.push((key, value));
        }
        let map = builder.canonical_map_from_destination_ordered_roots(&pairs)?;
        let tuple = builder.tuple(&[map])?;
        builder.select_result(tuple)
    })
    .unwrap()
    .prepare_same_vm_process_term_build_with_transient_pins(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        0,
        0,
    )
    .unwrap();
    let base = RegionSetFragmentInstallVHeapBase::default();
    let root = sender
        .install_prepared_term_build(&domain.lease, Box::new([]), base, plan)
        .unwrap()
        .exported_root;
    let copied_words = sender
        .with_term_ref(&domain.lease, root, |term| term.flat_copy_words())
        .unwrap()
        .unwrap() as usize;
    assert_ne!(
        copied_words,
        2 + 4 + 2 * 33,
        "HAMT routes change the map shell"
    );
    let physical_words = LiveB5Source::open_region_set_detach(&sender)
        .unwrap()
        .descriptor
        .young_len;
    let mut undersized = FreshDirectInput::empty();
    undersized.capacity = 16;
    let mut undersized_receiver = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: undersized,
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            descriptor_capacity: 4,
        },
    )
    .unwrap();
    let original = owner_projection_state(&undersized_receiver);
    undersized_receiver
        .with_prepared_resident_message_copy(
            &sender,
            &domain.lease,
            &[root],
            base,
            Some(RegionSetIncomingMessageAllocation::new(copied_words)),
            |loan| assert!(loan.is_none(), "the physical tail must fit"),
        )
        .unwrap();
    assert_eq!(original, owner_projection_state(&undersized_receiver));
    undersized_receiver.close();

    for (free, expect_fragment) in [(copied_words, true), (copied_words + 1, false)] {
        let mut young = FreshDirectInput::empty();
        young.capacity = physical_words;
        let mut receiver = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young,
                old: FreshDirectInput::empty(),
                resident_descriptors: Box::new([]),
                descriptor_capacity: 4,
            },
        )
        .unwrap();
        let commit = receiver
            .with_prepared_resident_message_copy(
                &sender,
                &domain.lease,
                &[root],
                base,
                Some(RegionSetIncomingMessageAllocation::new(free)),
                |loan| {
                    loan.expect("large flat map still copies directly")
                        .commit()
                        .unwrap()
                },
            )
            .unwrap();
        assert_eq!(commit.fragment_words > 0, expect_fragment, "free {free}");
        receiver.close();
    }
    sender.close();
}

#[test]
fn resource_magic_reference_produces_reference_class_and_recovers_same_vm() {
    let domain = Domain::new();
    let (resource, _close_calls, _drops) = resource_fixture(None);

    let mut owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let stale = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();

    let res_clone1 = resource.clone();
    let res_clone2 = resource.clone();
    let plan = PreparedTermBuildPlan::build(1, move |builder, _roots| {
        let r1 = builder.resource_magic_reference(res_clone1)?;
        let r2 = builder.resource_magic_reference(res_clone2)?;
        let tuple = builder.tuple(&[r1, r2])?;
        builder.select_result(tuple)
    })
    .unwrap()
    .into_transfer()
    .restore()
    .prepare_same_vm_process_term_build(
        |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([0])).unwrap(),
    )
    .unwrap()
    .into_owner_transfer()
    .restore();

    let commit = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([stale]),
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 0,
                old_binary_words: 0,
            },
            plan,
        )
        .unwrap();

    let root = commit.exported_root;
    let mut field1 = ExecutionWord::nil();
    let mut field2 = ExecutionWord::nil();
    assert!(
        owner
            .project_owner_tuple_element_into(root, 0, &mut field1)
            .unwrap()
    );
    assert!(
        owner
            .project_owner_tuple_element_into(root, 1, &mut field2)
            .unwrap()
    );

    // Both fields must classify as LexicalTermClass::Reference
    let class1 = owner
        .with_term_ref(&domain.lease, field1, |term| term.class().unwrap())
        .unwrap();
    assert_eq!(class1, LexicalTermClass::Reference);

    let class2 = owner
        .with_term_ref(&domain.lease, field2, |term| term.class().unwrap())
        .unwrap();
    assert_eq!(class2, LexicalTermClass::Reference);

    // Both fields project back to the same ResourceRef via as_resource_ref
    let recovered_ref1 = owner
        .with_term_ref(&domain.lease, field1, |term| {
            term.as_resource_ref()
                .unwrap()
                .expect("must project as ResourceRef")
        })
        .unwrap();
    assert!(resource.ptr_eq(&recovered_ref1));

    let recovered_ref2 = owner
        .with_term_ref(&domain.lease, field2, |term| {
            term.as_resource_ref()
                .unwrap()
                .expect("must project as ResourceRef")
        })
        .unwrap();
    assert!(resource.ptr_eq(&recovered_ref2));

    // with_resource_view works
    let viewed_type = owner
        .with_term_ref(&domain.lease, field1, |term| {
            term.with_resource_view(|type_name, _any| type_name)
                .unwrap()
                .expect("must project resource view")
        })
        .unwrap();
    assert_eq!(viewed_type, resource.type_name());

    // Both fields reuse the same magic reference identity (R1 == R2)
    let id1 = owner
        .with_term_ref(&domain.lease, field1, |term| {
            term.with_magic_ref(|reference, _payload| reference.clone())
                .unwrap()
                .expect("must be magic ref")
        })
        .unwrap();
    let id2 = owner
        .with_term_ref(&domain.lease, field2, |term| {
            term.with_magic_ref(|reference, _payload| reference.clone())
                .unwrap()
                .expect("must be magic ref")
        })
        .unwrap();
    assert_eq!(id1, id2);
    assert_eq!(id1.words(), id2.words());

    // Display string formats as #Ref<...>
    let display = format!("{id1}");
    assert!(
        display.starts_with("#Ref<"),
        "expected #Ref<...>, got {display}"
    );

    // Same-VM recovery via domain.vm.recover_magic_reference returns the payload
    let recovered_payload = domain
        .vm
        .recover_magic_reference(&id1)
        .expect("recovers magic ref");
    let inner_res = recovered_payload
        .downcast_ref::<ResourceRef>()
        .expect("downcast to ResourceRef");
    assert!(resource.ptr_eq(inner_res));

    drop(resource);
    drop(recovered_ref1);
    drop(recovered_ref2);
    drop(recovered_payload);
    owner.close();

    // After all strong handles to the resource allocation drop, recovery fails
    assert!(domain.vm.recover_magic_reference(&id1).is_none());
}

/// A message holding leased binaries copies each window into the receiver with
/// its own reference on the shared payload, charging OTP's sub-binary window and
/// carrier reference, including when both occurrences name one source window.
#[test]
fn lexical_peer_message_copy_carries_each_leased_binary_occurrence() {
    let domain = Domain::new();
    let first: Vec<u8> = (0..200u8).collect();
    let second: Vec<u8> = (0..150u8).rev().collect();
    let build_receiver = || {
        let mut young = FreshDirectInput::empty();
        young.capacity = 64;
        let receiver = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young,
                old: FreshDirectInput::empty(),
                resident_descriptors: Box::new([]),
                descriptor_capacity: 16,
            },
        )
        .unwrap();
        receiver
            .grow_stopped_inner(
                Some(&domain.lease),
                Box::new([]),
                B5Growth {
                    young_capacity: 128,
                    old_capacity: 0,
                    cold_capacity: 32,
                },
                RelocationFaultSelector::default(),
            )
            .unwrap_or_else(|failure| panic!("growth: {:?}", failure.rejection))
            .owner
    };
    for shared in [false, true] {
        let mut sender = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let a = builder.binary(OwnedBinaryBytes::from_vec(first.clone()))?;
            let b = if shared {
                a
            } else {
                builder.binary(OwnedBinaryBytes::from_vec(second.clone()))?
            };
            let value = builder.tuple(&[a, b])?;
            builder.select_result(value)
        })
        .unwrap()
        .prepare_same_vm_process_term_build_with_transient_pins(
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            0,
            0,
        )
        .unwrap();
        let base = RegionSetFragmentInstallVHeapBase::default();
        let root = sender
            .install_prepared_term_build(&domain.lease, Box::new([]), base, plan)
            .unwrap()
            .exported_root;
        let copied_words = sender
            .with_term_ref(&domain.lease, root, |term| term.flat_copy_words())
            .unwrap()
            .unwrap();
        let mut receiver = build_receiver();
        let outcome = receiver
            .with_prepared_resident_message_copy(
                &sender,
                &domain.lease,
                &[root],
                base,
                None,
                |loan| {
                    loan.map(|loan| {
                        assert_eq!(loan.message_copy_words(0), Some(3 + 8 + 8));
                        assert_eq!(loan.message_copy_words(1), None);
                        loan.commit().unwrap()
                    })
                },
            )
            .unwrap();
        let mut commit = outcome.expect("each leased occurrence copies directly");
        assert_eq!(commit.allocation_words, 3 + 8 + 8);
        assert_eq!(commit.allocation_words as u64, copied_words);
        let output = commit.take_cohort_outputs().unwrap()[0];
        let mut fields = [ExecutionWord::nil(); 2];
        for (element, expected) in [&first, if shared { &first } else { &second }]
            .into_iter()
            .enumerate()
        {
            assert!(
                receiver
                    .project_owner_tuple_element_into(output, element, &mut fields[element])
                    .unwrap()
            );
            let bytes = receiver
                .with_term_ref(&domain.lease, fields[element], |term| {
                    term.as_binary_bytes()
                })
                .unwrap()
                .unwrap()
                .unwrap();
            assert_eq!(&bytes, expected, "element {element}");
        }
        assert_ne!(fields[0], fields[1], "each occurrence has its own window");
        sender.close();
        receiver.close();
    }
}

#[test]
fn lexical_peer_message_copy_reads_active_and_once_writable_windows() {
    let domain = Domain::new();
    for byte_count in [2, 100] {
        let bytes = vec![0x5a; byte_count];
        for pinned in [false, true] {
            let (mut sender, active, leased) =
                active_writable_fixture(&domain, 128, &bytes, (byte_count * 8) as u64);
            if pinned {
                sender.pin_active_writable_slots(&[0]);
            }
            let mut receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
            receiver = receiver
                .grow_stopped_inner(
                    Some(&domain.lease),
                    Box::new([]),
                    B5Growth {
                        young_capacity: 64,
                        old_capacity: 0,
                        cold_capacity: 16,
                    },
                    RelocationFaultSelector::default(),
                )
                .unwrap_or_else(|failure| panic!("receiver growth: {:?}", failure.rejection))
                .owner;
            let mut commit = receiver
                .with_prepared_resident_message_copy(
                    &sender,
                    &domain.lease,
                    &[active, leased, active],
                    RegionSetFragmentInstallVHeapBase::default(),
                    None,
                    |loan| {
                        loan.map(|loan| {
                            for role in 0..3 {
                                assert_eq!(loan.message_copy_words(role), Some(8),
                            "a BinRef-backed occurrence retains its copy shell even when small");
                            }
                            loan.commit().unwrap()
                        })
                    },
                )
                .unwrap()
                .expect("each writable-history window copies directly");
            assert_eq!(commit.allocation_words, 3 * 8);
            let outputs = commit.take_cohort_outputs().unwrap();
            assert_eq!(outputs.len(), 3);
            assert_ne!(outputs[0], outputs[1]);
            assert_ne!(outputs[0], outputs[2]);
            assert_ne!(outputs[1], outputs[2]);
            for (index, expected) in [
                &bytes[..],
                &bytes[usize::from(byte_count >= 66)..],
                &bytes[..],
            ]
            .into_iter()
            .enumerate()
            {
                let observed = receiver
                    .with_term_ref(&domain.lease, outputs[index], |term| term.as_binary_bytes())
                    .unwrap()
                    .unwrap()
                    .unwrap();
                assert_eq!(&observed, expected, "window {index}, pinned {pinned}");
            }
            assert_eq!(
                receiver.scan_binary_vheap(&outputs).unwrap().young_words,
                3 * (bytes.len() / BEAM_WORD_BYTES)
            );
            sender.close();
            receiver.close();
        }
    }
}

#[test]
fn gap_register_row_99_call_memory_allocation_quantities() {
    // 1. FlatMap: 0 pairs -> 3 words, 1 pair -> 6 words, 2 pairs -> 4 + 2*2 = 8 words
    let empty_map_plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let map = builder.ordered_atom_map(&[])?;
        builder.select_result(map)
    })
    .unwrap();
    assert_eq!(semantic_graph(&empty_map_plan).allocation_words, 3);

    let single_map_plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let k = builder.atom(Atom::from_utf8(b"k").unwrap())?;
        let v = builder.small(1)?;
        let map = builder.singleton_map(k, v)?;
        builder.select_result(map)
    })
    .unwrap();
    assert_eq!(semantic_graph(&single_map_plan).allocation_words, 6);

    let k1 = Atom::from_utf8(b"a").unwrap();
    let k2 = Atom::from_utf8(b"b").unwrap();
    let two_pair_map_plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let v1 = builder.small(1)?;
        let v2 = builder.small(2)?;
        let map = builder.ordered_atom_map(&[(k1, v1), (k2, v2)])?;
        builder.select_result(map)
    })
    .unwrap();
    assert_eq!(semantic_graph(&two_pair_map_plan).allocation_words, 8);

    // 2. Direct binaries:
    // 0 bytes (0 bits) -> heap_bits_size(0) = 2 words (thing_word + size)
    let bin0_plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let bin = builder.binary(OwnedBinaryBytes::from_vec(Vec::new()))?;
        builder.select_result(bin)
    })
    .unwrap();
    assert_eq!(semantic_graph(&bin0_plan).allocation_words, 2);

    // 8 bytes (64 bits) -> 2 + 1 = 3 words
    let bin8_plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let bin = builder.binary(OwnedBinaryBytes::from_vec(vec![1, 2, 3, 4, 5, 6, 7, 8]))?;
        builder.select_result(bin)
    })
    .unwrap();
    assert_eq!(semantic_graph(&bin8_plan).allocation_words, 3);

    // 64 bytes (512 bits) -> 2 + 8 = 10 words
    let bin64_plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let bin = builder.binary(OwnedBinaryBytes::from_vec(vec![42_u8; 64]))?;
        builder.select_result(bin)
    })
    .unwrap();
    assert_eq!(semantic_graph(&bin64_plan).allocation_words, 10);

    // 65 bytes (520 bits) -> 8 words (ERL_REFC_BITS_WORDS)
    let bin65_plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let bin = builder.binary(OwnedBinaryBytes::from_vec(vec![42_u8; 65]))?;
        builder.select_result(bin)
    })
    .unwrap();
    assert_eq!(semantic_graph(&bin65_plan).allocation_words, 8);

    // Leased active writable binary (e.g. active_writable_binary(64)) -> 8 words (ERL_REFC_BITS_WORDS)
    let leased_writable_plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let bin = builder.active_writable_binary(64)?;
        builder.select_result(bin)
    })
    .unwrap();
    assert_eq!(semantic_graph(&leased_writable_plan).allocation_words, 8);

    // An independently staged context owns its inline source as well as its
    // five-word context. The original resident root is not part of this plan.
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let inline_bytes = vec![0x42_u8; 16];
    let init_plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let bin = builder.binary(OwnedBinaryBytes::from_vec(inline_bytes))?;
        builder.select_result(bin)
    })
    .unwrap()
    .prepare_same_vm_process_term_build_with_transient_pins(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        0,
        0,
    )
    .unwrap();
    let commit = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            init_plan,
        )
        .unwrap();
    let match_source = owner
        .with_owner_term_ref(commit.exported_root, |term| {
            term.prepare_binary_match_source().unwrap().unwrap()
        })
        .unwrap();
    assert!(matches!(
        match_source.backing,
        PreparedResidentBinaryMatchBacking::Inline(_)
    ));
    let match_plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let ctx = builder.binary_match_context(&match_source)?;
        builder.select_result(ctx)
    })
    .unwrap();
    assert_eq!(
        semantic_graph(&match_plan).allocation_words,
        9,
        "the independent inline source and context are both allocated"
    );

    // 3. Fun: local fun with 2 env terms -> 2 + 2 = 4 words; external fun -> 0 words
    let creator = domain.vm.mint_pid(0, 0).unwrap();
    let local_fun_plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let e1 = builder.small(10)?;
        let e2 = builder.small(20)?;
        let fun = builder.loaded_local_fun(
            Atom::from_utf8(b"mod").unwrap(),
            Atom::from_utf8(b"fun").unwrap(),
            creator.clone(),
            1,
            23,
            11,
            -9,
            37,
            Some([0xa5; 16]),
            &[e1, e2],
        )?;
        builder.select_result(fun)
    })
    .unwrap();
    assert_eq!(semantic_graph(&local_fun_plan).allocation_words, 4);

    let ext_fun_plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let fun = builder.external_fun(
            Atom::from_utf8(b"mod").unwrap(),
            Atom::from_utf8(b"fun").unwrap(),
            1,
        )?;
        builder.select_result(fun)
    })
    .unwrap();
    assert_eq!(semantic_graph(&ext_fun_plan).allocation_words, 0);

    // 4. Temporary writable binary from placeholder:
    // Inline result: 2 words plus its rounded payload, charged at creation.
    let small_placeholder = OwnedBitstringBytes::try_from_vec(vec![0xaa; 16], 16 * 8).unwrap();
    let small_writable_plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let writer = builder.fresh_writable_from_placeholder(&small_placeholder)?;
        builder.select_result(writer)
    })
    .unwrap();
    assert_eq!(semantic_graph(&small_writable_plan).allocation_words, 4);

    // > 64 bytes -> 8 words
    let large_placeholder = OwnedBitstringBytes::try_from_vec(vec![0xbb; 70], 70 * 8).unwrap();
    let large_writable_plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let writer = builder.fresh_writable_from_placeholder(&large_placeholder)?;
        builder.select_result(writer)
    })
    .unwrap();
    assert_eq!(semantic_graph(&large_writable_plan).allocation_words, 8);
}

#[test]
fn canonical_large_map_build_hashes_nested_keys_through_its_output_routes() {
    let domain = Domain::new();
    let budget = CanonicalMapBuildBudget::new(64, 4096, usize::MAX, 1 << 20);
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let mut inner = Vec::new();
        for key in 0..33 {
            inner.push((builder.small(key)?, builder.small(key + 100)?));
        }
        let inner = builder.canonical_map(&inner, budget)?;
        let mut outer = Vec::new();
        for key in 0..32 {
            outer.push((builder.small(key)?, builder.small(key + 200)?));
        }
        outer.push((inner, builder.small(777)?));
        let outer = builder.canonical_map(&outer, budget)?;
        builder.select_result(outer)
    })
    .unwrap();
    assert_eq!(
        semantic_graph(&plan)
            .nodes
            .iter()
            .filter(|node| matches!(node, TermBuildNode::HamtMap { .. }))
            .count(),
        2
    );
    assert!(
        semantic_graph(&plan)
            .direct_starts
            .iter()
            .any(|start| start.is_private())
    );
    let plan = plan
        .prepare_same_vm_process_term_build(
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
        )
        .unwrap();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let commit = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap();
    let inner =
        PersistentRoot::from_nested_store_edge(PersistentNestedStoreEdge::from_shared(Arc::new(
            PersistentMapStore::from_hamt_pairs_last_wins(
                domain.vm.clone(),
                (0..33)
                    .map(|key| (persistent_small(key), persistent_small(key + 100)))
                    .collect(),
            )
            .unwrap(),
        )));
    let expected =
        PersistentRoot::from_nested_store_edge(PersistentNestedStoreEdge::from_shared(Arc::new(
            PersistentMapStore::from_hamt_pairs_last_wins(
                domain.vm.clone(),
                (0..32)
                    .map(|key| (persistent_small(key), persistent_small(key + 200)))
                    .chain([(inner, persistent_small(777))])
                    .collect(),
            )
            .unwrap(),
        )));
    let hash_source = PersistentMapStore::new_dynamic(domain.vm.clone());
    let expected_hash = hash_source.map_update_hash_for_test(&expected).unwrap();
    assert_eq!(
        owner
            .with_owner_term_ref(commit.exported_root, |term| term.exact_hash().unwrap())
            .unwrap(),
        expected_hash
    );
    let before_copy = owner_projection_state(&owner);
    let mut receiver = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: direct_input_with_capacity(0, 4096, DirectStartShape::Boxed),
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            descriptor_capacity: 0,
        },
    )
    .unwrap();
    let copied = receiver
        .with_prepared_resident_message_copy(
            &owner,
            &domain.lease,
            &[commit.exported_root],
            RegionSetFragmentInstallVHeapBase::default(),
            None,
            |loan| {
                loan.expect("the receiver has room for the actual HAMT message graph")
                    .commit()
                    .unwrap()
            },
        )
        .unwrap();
    assert_eq!(owner_projection_state(&owner), before_copy);
    assert_eq!(
        receiver
            .map_update_direct_hamt_shape(copied.exported_root)
            .unwrap()
            .unwrap()
            .1,
        33
    );
    assert_eq!(
        receiver
            .with_owner_term_ref(copied.exported_root, |term| term.exact_hash().unwrap())
            .unwrap(),
        expected_hash
    );
    receiver.close();
    let detached = owner
        .detach_fragment_root_batch_for_test(&domain.lease, &[commit.exported_root])
        .result
        .unwrap();
    let actual = PersistentRoot::from_fragment_group(
        detached
            .fragment
            .into_shared()
            .unwrap()
            .publish_roots()
            .unwrap(),
        0,
    )
    .unwrap();
    let table = PersistentMapStore::from_hamt_pairs_last_wins(
        domain.vm.clone(),
        vec![(expected, persistent_small(999))],
    )
    .unwrap();
    assert_eq!(
        table
            .lookup_root(&actual)
            .unwrap()
            .unwrap()
            .as_inline()
            .unwrap()
            .as_small(),
        Some(999)
    );
    owner.close();
}

#[test]
fn selected_large_map_build_yields_inside_hashes_and_route_placement() {
    let mut session = SelectedTermBuildSession::new();
    for key in (0..40).rev() {
        session
            .apply_bounded(SelectedTermBuildStep::Small(key), 1)
            .unwrap();
        session
            .apply_bounded(SelectedTermBuildStep::Small(key + 100), 1)
            .unwrap();
    }
    let mut saw_hash = false;
    let mut saw_route = false;
    loop {
        let progress = session
            .apply_bounded(
                SelectedTermBuildStep::Map {
                    pair_count: 40,
                    budget: CanonicalMapBuildBudget::new(64, 4096, usize::MAX, 1 << 20),
                },
                1,
            )
            .unwrap();
        if let Some(SelectedTermBuildPending::MapSort(sort)) = &session.pending {
            saw_hash |= matches!(sort.phase, SelectedTermBuildMapPhase::Hash { .. });
            saw_route |= matches!(sort.phase, SelectedTermBuildMapPhase::Route { .. });
        }
        match progress {
            SelectedTermBuildProgress::Pending { work } => assert_eq!(work, 1),
            SelectedTermBuildProgress::Complete { work } => {
                assert_eq!(work, 1);
                break;
            }
        }
    }
    assert!(saw_hash && saw_route);
    let plan = session.finish().unwrap();
    let TermBuildValue::Node(map) = semantic_graph(&plan).values[semantic_graph(&plan).root] else {
        panic!("a map has a node");
    };
    assert!(matches!(
        semantic_graph(&plan).nodes[map],
        TermBuildNode::HamtMap { .. }
    ));
    assert!(
        semantic_graph(&plan)
            .direct_starts
            .iter()
            .any(|start| start.is_private())
    );
}

#[test]
fn flat_birth_normalizes_resolved_atom_run_with_paired_cold_values() {
    let domain = Domain::new();
    let z = Atom::from_utf8(b"zz_flat_birth_resolved").unwrap();
    let a = Atom::from_utf8(b"aa_flat_birth_resolved").unwrap();
    let z_index = atom_registry::intern_atom(&z).index();
    let a_index = atom_registry::intern_atom(&a).index();
    assert!(z_index < a_index);
    for fitting in [false, true] {
        for (imported, staged) in [(false, false), (true, false), (false, true)] {
            let mut owner = if fitting {
                RegionSetOwner::build(
                    &domain.lease,
                    FreshB5Input {
                        young: direct_input_with_capacity(0, 128, DirectStartShape::Cons),
                        old: FreshDirectInput::empty(),
                        resident_descriptors: vec![Some(cold_integer(1)), Some(cold_integer(2))]
                            .into_boxed_slice(),
                        descriptor_capacity: 2,
                    },
                )
                .unwrap()
            } else {
                RegionSetOwner::build_empty(&domain.lease).unwrap()
            };
            if fitting {
                owner
                    .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Minor, &mut [])
                    .unwrap();
                assert_eq!(owner.live_header().unwrap().free_cold_slots.len(), 2);
            }
            let before = owner.owner_identity().unwrap();
            let roots = [
                ExecutionWord::atom(a_index).unwrap(),
                ExecutionWord::atom(z_index).unwrap(),
            ];
            let plan = PreparedTermBuildPlan::build(2, |builder, roots| {
                let (a, z) = if staged {
                    (builder.atom(a.clone())?, builder.atom(z.clone())?)
                } else {
                    (
                        builder.existing(roots.get(0).unwrap())?,
                        builder.existing(roots.get(1).unwrap())?,
                    )
                };
                let number = builder.small(-1)?;
                let empty = builder.tuple(&[])?;
                let av = builder.float(11.5)?;
                let zv = builder.float(22.5)?;
                let other = builder.small(33)?;
                let map = builder.canonical_map_from_destination_ordered_roots(&[
                    (number, other),
                    (a, av),
                    (z, zv),
                    (empty, other),
                ])?;
                builder.select_result(map)
            })
            .unwrap();
            let map = if imported {
                let plan = plan
                    .prepare_same_vm_owned_term_term_build(
                        vec![
                            OwnedTerm::portable_atom(a.clone()),
                            OwnedTerm::portable_atom(z.clone()),
                        ],
                        |atom| {
                            Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom))
                        },
                    )
                    .unwrap();
                owner
                    .install_prepared_same_vm_owned_term_term_build(
                        &domain.lease,
                        Box::new([]),
                        plan,
                        RegionSetFragmentInstallVHeapBase::default(),
                    )
                    .unwrap()
                    .exported_root
            } else {
                let plan = plan
                    .prepare_same_vm_process_term_build(
                        |atom| {
                            Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom))
                        },
                        TermBuildRootMap::from_complete_inventory_ordinals(2, Box::new([0, 1]))
                            .unwrap(),
                    )
                    .unwrap();
                owner
                    .install_prepared_term_build(
                        &domain.lease,
                        Box::new(roots),
                        RegionSetFragmentInstallVHeapBase::default(),
                        plan,
                    )
                    .unwrap()
                    .exported_root
            };
            assert_eq!(owner.owner_identity().unwrap() == before, fitting);
            let keys = owner
                .map_update_direct_flat_shape(map)
                .unwrap()
                .unwrap()
                .keys_tuple;
            for (index, expected) in [(1, roots[1]), (2, roots[0])] {
                let mut key = ExecutionWord::nil();
                assert!(
                    owner
                        .project_owner_tuple_element_into(keys, index, &mut key)
                        .unwrap()
                );
                assert_eq!(key, expected);
            }
            let cold_before = owner_projection_state(&owner).descriptor.cold_len;
            owner
                .with_owner_term_ref(map, |map| {
                    let mut keys = [ExecutionWord::nil(); 32];
                    let mut values = [ExecutionWord::nil(); 32];
                    assert_eq!(
                        map.project_flat_map_exact_entries_into(&mut keys, &mut values),
                        Ok(Some(4))
                    );
                    assert_eq!(keys[1..3], [roots[0], roots[1]]);
                    let mut index = 0;
                    assert_eq!(
                        map.visit_flat_map_exact_entries(|key, value| {
                            assert_eq!(key.execution_word(), keys[index]);
                            assert_eq!(value.execution_word(), values[index]);
                            match index {
                                0 => assert_eq!(key.as_small(), Some(-1)),
                                1 => {
                                    assert_eq!(key.as_atom().unwrap(), Some(a.clone()));
                                    assert_eq!(value.exact_f64().unwrap(), Some(11.5));
                                }
                                2 => {
                                    assert_eq!(key.as_atom().unwrap(), Some(z.clone()));
                                    assert_eq!(value.exact_f64().unwrap(), Some(22.5));
                                }
                                3 => assert_eq!(key.tuple_arity().unwrap(), Some(0)),
                                _ => unreachable!(),
                            }
                            index += 1;
                            true
                        }),
                        Ok(Some(4))
                    );
                })
                .unwrap();
            assert_eq!(
                owner_projection_state(&owner).descriptor.cold_len,
                cold_before
            );
            let mut seen = 0;
            owner
                .with_owner_term_ref(map, |map| {
                    map.visit_map_entries(|key, value| {
                        if let Some(atom) = key.as_atom().unwrap() {
                            let expected = if atom == a {
                                11.5
                            } else {
                                assert_eq!(atom, z);
                                22.5
                            };
                            assert_eq!(value.exact_f64().unwrap(), Some(expected));
                            seen += 1;
                        }
                        true
                    })
                    .unwrap();
                })
                .unwrap();
            assert_eq!(seen, 2);
            owner.close();
        }
    }
}

#[test]
fn lexical_peer_message_copy_preserves_global_export_fun_across_hops() {
    fn receiver(domain: &Domain) -> RegionSetOwner {
        let mut young = FreshDirectInput::empty();
        young.capacity = 512;
        RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young,
                old: FreshDirectInput::empty(),
                resident_descriptors: Box::new([]),
                descriptor_capacity: 64,
            },
        )
        .unwrap()
    }
    fn carriers(
        owner: &RegionSetOwner,
        lease: &SchedulerTermLease,
        mut list: ExecutionWord,
    ) -> Vec<FunCarrier> {
        let mut result = Vec::new();
        for _ in 0..17 {
            let (carrier, tail) = owner
                .with_term_ref(lease, list, |term| {
                    term.with_cons(|head, tail| {
                        let DecodedExecutionWord::External(reference) =
                            head.execution_word().decode().unwrap()
                        else {
                            panic!("the copied head remains a fun")
                        };
                        let source = LiveB5Source::open_region_set_detach(owner).unwrap();
                        let (_, plan, record) = source
                            .record_pointer((reference.owner_slot() - 1) as usize)
                            .unwrap();
                        assert_eq!(plan.kind, DescriptorRecordKind::ResidentFun);
                        (record.fun().carrier, tail.execution_word())
                    })
                    .unwrap()
                    .unwrap()
                })
                .unwrap();
            result.push(carrier);
            list = tail;
        }
        assert_eq!(list, ExecutionWord::nil());
        result
    }
    let domain = Domain::new();
    let mut sender = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let fun = builder.external_fun(Atom::known("erlang"), Atom::known("self"), 0)?;
        let mut list = builder.nil()?;
        for _ in 0..17 {
            list = builder.cons(fun, list)?;
        }
        builder.select_result(list)
    })
    .unwrap()
    .prepare_same_vm_process_term_build_with_transient_pins(
        |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        0,
        0,
    )
    .unwrap();
    let root = sender
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap()
        .exported_root;
    assert_eq!(
        carriers(&sender, &domain.lease, root),
        vec![FunCarrier::GlobalExport; 17]
    );
    let mut first = receiver(&domain);
    let mut copied = first
        .with_prepared_resident_message_copy(
            &sender,
            &domain.lease,
            &[root, root],
            RegionSetFragmentInstallVHeapBase::default(),
            Some(RegionSetIncomingMessageAllocation::new(103)),
            |loan| {
                let loan = loan.unwrap();
                assert_eq!(loan.message_copy_words(0), Some(34));
                assert_eq!(loan.message_copy_words(1), Some(68));
                assert!(!loan.requires_fragment_slot());
                loan.commit().unwrap()
            },
        )
        .unwrap();
    assert_eq!(copied.allocation_words, 102);
    let outputs = copied.take_cohort_outputs().unwrap();
    assert_eq!(
        carriers(&first, &domain.lease, outputs[0]),
        vec![FunCarrier::GlobalExport; 17]
    );
    assert_eq!(
        carriers(&first, &domain.lease, outputs[1]),
        vec![FunCarrier::CopiedExternal; 17]
    );
    for (source, words, carrier) in [
        (outputs[0], 34, FunCarrier::GlobalExport),
        (outputs[1], 68, FunCarrier::CopiedExternal),
    ] {
        for (free, fragment) in [(words, true), (words + 1, false)] {
            let mut second = receiver(&domain);
            let result = second
                .with_prepared_resident_message_copy(
                    &first,
                    &domain.lease,
                    &[source],
                    RegionSetFragmentInstallVHeapBase::default(),
                    Some(RegionSetIncomingMessageAllocation::new(free)),
                    |loan| {
                        let loan = loan.unwrap();
                        assert_eq!(loan.message_copy_words(0), Some(words));
                        assert_eq!(loan.requires_fragment_slot(), fragment);
                        loan.commit().unwrap()
                    },
                )
                .unwrap();
            assert_eq!(result.allocation_words, words);
            assert_eq!(
                carriers(&second, &domain.lease, result.exported_root),
                vec![carrier; 17]
            );
            second.close();
        }
    }
    first.close();
    sender.close();
}

#[test]
fn same_owner_area_fun_copy_retains_payload_and_copies_ordinary_label() {
    let domain = Domain::new();
    let fun = EtfTerm::Export(erly_etf::Export {
        module: Atom::known("erlang"),
        function: Atom::known("self"),
        arity: 0,
    });
    let cohort = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&fun)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let area = cohort.resident_literal_area().unwrap();
    area.enable_admission().unwrap();
    let mut young = FreshDirectInput::empty();
    young.capacity = 64;
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young,
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            descriptor_capacity: 16,
        },
    )
    .unwrap();
    let root = owner
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([]),
            prepare_module_literal_batch(&cohort, &[0], &domain.lease),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap()
        .exported_roots[0];
    let mut result = owner
        .with_prepared_same_owner_message_conversion(
            &domain.lease,
            root,
            Some(root),
            RegionSetFragmentInstallVHeapBase::default(),
            |attempt| {
                let RegionSetSameOwnerMessageConversionAttempt::Fit(loan) = attempt else {
                    panic!("the ordinary label fits")
                };
                assert_eq!(loan.message_copy_words(0), Some(0));
                assert_eq!(loan.message_copy_words(1), Some(2));
                loan.commit().unwrap()
            },
        )
        .unwrap();
    assert_eq!(result.allocation_words, 2);
    let outputs = result.take_cohort_outputs().unwrap();
    assert_eq!(
        outputs[0], root,
        "the original literal payload remains the original Area selection"
    );
    let source = LiveB5Source::open_region_set_detach(&owner).unwrap();
    let DecodedExecutionWord::External(reference) = outputs[1].decode().unwrap() else {
        panic!("the label remains a fun")
    };
    let (_, plan, record) = source
        .record_pointer((reference.owner_slot() - 1) as usize)
        .unwrap();
    assert_eq!(plan.kind, DescriptorRecordKind::ResidentFun);
    assert_eq!(record.fun().carrier, FunCarrier::CopiedExternal);
    owner.close();
}

#[test]
fn same_owner_zero_stock_message_values_keep_original_words() {
    let domain = Domain::new();
    let base = RegionSetFragmentInstallVHeapBase::default();
    for family in 0..3 {
        let mut young = FreshDirectInput::empty();
        young.capacity = 64;
        let mut owner = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young,
                old: FreshDirectInput::empty(),
                resident_descriptors: Box::new([]),
                descriptor_capacity: 32,
            },
        )
        .unwrap();
        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let value = match family {
                0 => builder.external_fun(Atom::known("erlang"), Atom::known("self"), 0)?,
                1 => builder.pid(domain.vm.mint_pid(0, 0).unwrap())?,
                _ => builder.port(domain.vm.mint_port(37).unwrap())?,
            };
            builder.select_result(value)
        })
        .unwrap()
        .prepare_same_vm_process_term_build_with_transient_pins(
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
            0,
            0,
        )
        .unwrap();
        let root = owner
            .install_prepared_term_build(&domain.lease, Box::new([]), base, plan)
            .unwrap()
            .exported_root;
        let before = owner_projection_state(&owner);
        let result = owner
            .with_prepared_same_owner_message_conversion(
                &domain.lease,
                root,
                None,
                base,
                |attempt| {
                    let RegionSetSameOwnerMessageConversionAttempt::Fit(loan) = attempt else {
                        panic!("zero stock requires no new tail")
                    };
                    assert_eq!(loan.message_copy_words(0), Some(0));
                    assert!(!loan.requires_fragment_slot());
                    loan.commit().unwrap()
                },
            )
            .unwrap();
        assert_eq!(result.exported_root, root);
        assert_eq!(result.allocation_words, 0);
        assert_eq!(result.fragment_words, 0);
        assert_eq!(owner_projection_state(&owner), before);
        if family != 0 {
            owner
                .with_prepared_same_owner_message_conversion(
                    &domain.lease,
                    root,
                    Some(root),
                    base,
                    |attempt| {
                        let RegionSetSameOwnerMessageConversionAttempt::Fit(loan) = attempt else {
                            panic!("ordinary local identity is also immediate")
                        };
                        assert_eq!(loan.message_copy_words(1), Some(0));
                        assert!(!loan.requires_fragment_slot());
                        let mut result = loan.commit().unwrap();
                        assert_eq!(
                            result.take_cohort_outputs().unwrap().as_ref(),
                            &[root, root]
                        );
                    },
                )
                .unwrap();
        }
        owner.close();
    }
}

#[test]
fn unused_atom_and_root_roles_survive_refusal_and_transfer() {
    let domain = Domain::new();
    let pid = domain.vm.mint_pid(47, 9).unwrap();
    let plan = PreparedTermBuildPlan::build(2, |builder, _roots| {
        let _unused = builder.atom(Atom::known("unused_leaf_atom"))?;
        let selected = builder.pid(pid.clone())?;
        builder.select_result(selected)
    })
    .unwrap()
    .into_transfer()
    .restore();
    assert_eq!(plan.complete_heap_words(), None);

    let (plan, rejection) = plan
        .prepare_same_vm_process_term_build_with_transient_pins_recovering(
            |_| -> Result<AtomIndex, &'static str> { Err("unused atom refused") },
            0,
            2,
        )
        .err()
        .expect("even an unselected atom must resolve");
    assert!(matches!(
        rejection,
        TermBuildPlanPreparationRejection::AtomResolution("unused atom refused")
    ));
    let (plan, rejection) = plan
        .prepare_same_vm_process_term_build_with_transient_pins_recovering(
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            0,
            1,
        )
        .err()
        .expect("unused declared roots still require their exact arity");
    assert!(matches!(
        rejection,
        TermBuildPlanPreparationRejection::RootMapArity {
            expected: 2,
            observed: 1
        }
    ));
    let resolved = plan
        .prepare_same_vm_process_term_build_with_transient_pins(
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
            0,
            2,
        )
        .unwrap()
        .into_owner_transfer()
        .restore();
    let mut owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let first = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let second = owner
        .direct_execution_word_for_test(DirectSpace::Old, 0, DirectKind::Cons)
        .unwrap();
    let commit = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([first, second]),
            RegionSetFragmentInstallVHeapBase::default(),
            resolved,
        )
        .unwrap();
    assert_resident_pid(&owner, commit.exported_root, &pid);
    let roots = commit
        .rewritten_existing_roots
        .unwrap_or_else(|| Box::new([first, second]));
    assert_eq!(roots.len(), 2);
    let identity = owner.root_scan_identity(&domain.lease).unwrap();
    for root in roots.iter().copied() {
        owner.shallow_validate_root_word(&identity, root).unwrap();
    }
    owner
        .with_owner_term_ref(roots[0], |root| {
            assert_eq!(root.tuple_arity().unwrap(), Some(1));
            root.with_tuple_element(0, |element| assert!(element.is_nil()))
                .unwrap()
                .unwrap();
        })
        .unwrap();
    owner
        .with_owner_term_ref(roots[1], |root| {
            root.with_cons(|head, tail| {
                assert!(head.is_nil());
                assert!(tail.is_nil());
            })
            .unwrap()
            .unwrap();
        })
        .unwrap();
    owner.close();
}

#[test]
fn rootless_unused_atom_is_resolved_after_constructing_pid() {
    let domain = Domain::new();
    let pid = domain.vm.mint_pid(49, 3).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let _unused = builder.atom(Atom::known("unused_leaf_atom"))?;
        let selected = builder.pid(pid.clone())?;
        builder.select_result(selected)
    })
    .unwrap();
    let (plan, rejection) = plan
        .prepare_same_vm_process_term_build_with_transient_pins_recovering(
            |_| -> Result<AtomIndex, &'static str> { Err("unused atom refused") },
            0,
            0,
        )
        .err()
        .expect("the first atom remains part of the prepared recipe");
    assert!(matches!(
        rejection,
        TermBuildPlanPreparationRejection::AtomResolution("unused atom refused")
    ));
    let prepared = plan
        .prepare_same_vm_process_term_build_with_transient_pins(
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
            0,
            0,
        )
        .unwrap();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let commit = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            prepared,
        )
        .unwrap();
    assert_resident_pid(&owner, commit.exported_root, &pid);
    owner.close();
}

#[test]
fn immediate_scalar_and_tuple_resident_copies_match_pricing_and_fragment_fallback() {
    let domain = Domain::new();
    let mut sender_young = FreshDirectInput::empty();
    sender_young.capacity = 64;
    let mut sender = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: sender_young,
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            descriptor_capacity: 0,
        },
    )
    .unwrap();
    let mut receiver_young = FreshDirectInput::empty();
    receiver_young.capacity = 64;
    let mut receiver = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: receiver_young,
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            descriptor_capacity: 0,
        },
    )
    .unwrap();
    let pid = domain.vm.mint_pid(12, 1).unwrap();
    let atom = atom_registry::intern_atom(&Atom::known("ok"));
    let scalars = [
        ExecutionWord::small(42).unwrap(),
        ExecutionWord::atom(atom.index()).unwrap(),
        ExecutionWord::nil(),
        ExecutionWord::empty_tuple(),
        ExecutionWord::local_pid(pid.id(), pid.serial()).unwrap(),
    ];
    let base = RegionSetFragmentInstallVHeapBase {
        young_binary_words: 128,
        old_binary_words: 512,
    };
    let heap_alloc = Some(RegionSetIncomingMessageAllocation::new(64));

    for scalar in scalars {
        receiver
            .with_prepared_resident_message_copy(
                &sender,
                &domain.lease,
                &[scalar],
                base,
                heap_alloc,
                |loan| {
                    let loan = loan.expect("immediate scalar message loan fits");
                    assert_eq!(loan.message_copy_words(0), Some(0));
                    assert!(!loan.requires_fragment_slot());
                    assert_eq!(loan.fragment_words(), 0);
                    let commit = loan.commit().unwrap();
                    assert_eq!(commit.exported_root, scalar);
                    assert_eq!(commit.allocation_words, 0);
                    assert_eq!(commit.constructed_objects, 0);
                    assert!(commit.fragment_span.is_none());
                    assert_eq!(commit.replacement_young_binary_words, 128);
                    assert_eq!(commit.replacement_old_binary_words, 512);
                },
            )
            .unwrap();
        receiver
            .with_prepared_resident_graph_copy(&sender, &domain.lease, &[scalar], base, |loan| {
                let loan = loan.expect("immediate scalar graph loan fits");
                assert_eq!(loan.message_copy_words(0), None);
                assert!(!loan.requires_fragment_slot());
                let commit = loan.commit().unwrap();
                assert_eq!(commit.exported_root, scalar);
                assert_eq!(commit.allocation_words, 0);
                assert_eq!(commit.replacement_young_binary_words, 128);
                assert_eq!(commit.replacement_old_binary_words, 512);
            })
            .unwrap();
    }

    let tuple_plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let elements = [
            builder.small(7)?,
            builder.atom(Atom::known("ok"))?,
            builder.nil()?,
            builder.tuple(&[])?,
        ];
        let tuple = builder.tuple(&elements)?;
        builder.select_result(tuple)
    })
    .unwrap()
    .prepare_same_vm_process_term_build_with_transient_pins(
        |name| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&name)),
        0,
        0,
    )
    .unwrap();
    let source_tuple = sender
        .install_prepared_term_build(&domain.lease, Box::new([]), base, tuple_plan)
        .unwrap()
        .exported_root;

    receiver
        .with_prepared_resident_message_copy(
            &sender,
            &domain.lease,
            &[source_tuple],
            base,
            heap_alloc,
            |loan| {
                let loan = loan.expect("on-heap immediate tuple copy fits");
                assert_eq!(loan.message_copy_words(0), Some(5));
                assert!(!loan.requires_fragment_slot());
                assert_eq!(loan.fragment_words(), 0);
                let commit = loan.commit().unwrap();
                assert_eq!(commit.allocation_words, 5);
                assert_eq!(commit.constructed_objects, 1);
                assert!(commit.fragment_span.is_none());
                commit.exported_root
            },
        )
        .map(|copied| {
            receiver
                .with_owner_term_ref(copied, |term| {
                    assert_eq!(term.tuple_arity().unwrap(), Some(4));
                    assert_eq!(
                        term.with_tuple_element(0, |el| el.as_small()).unwrap(),
                        Some(Some(7))
                    );
                    assert_eq!(
                        term.with_tuple_element(1, |el| el.as_atom()).unwrap(),
                        Some(Ok(Some(Atom::known("ok"))))
                    );
                    assert_eq!(
                        term.with_tuple_element(2, |el| el.is_nil()).unwrap(),
                        Some(true)
                    );
                    assert_eq!(
                        term.with_tuple_element(3, |el| el.tuple_arity()).unwrap(),
                        Some(Ok(Some(0)))
                    );
                })
                .unwrap();
        })
        .unwrap();

    receiver
        .with_prepared_resident_message_copy(
            &sender,
            &domain.lease,
            &[source_tuple],
            base,
            None,
            |loan| {
                let loan = loan.expect("off-heap immediate tuple falls back to fragment cursor");
                assert_eq!(loan.message_copy_words(0), Some(5));
                assert!(loan.requires_fragment_slot());
                assert_eq!(loan.fragment_words(), 5);
                let commit = loan.commit().unwrap();
                assert_eq!(commit.allocation_words, 5);
                assert_eq!(commit.fragment_words, 5);
                assert!(commit.fragment_span.is_some());
                commit.exported_root
            },
        )
        .map(|copied| {
            receiver
                .with_owner_term_ref(copied, |term| {
                    assert_eq!(term.tuple_arity().unwrap(), Some(4));
                    assert_eq!(
                        term.with_tuple_element(0, |el| el.as_small()).unwrap(),
                        Some(Some(7))
                    );
                })
                .unwrap();
        })
        .unwrap();

    sender.close();
    receiver.close();
}

#[test]
fn ets_borrowed_candidate_element_and_persistent_term_bound_literal_fast_paths() {
    // 1. ResidentEtsHashBorrowedCandidates::copy_candidate_element_in_young_cursor
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let make_pair = |a: i64, b: i64| -> OwnedTerm {
        let (root, _probe) = fragments.tuple_root(&[a, b]);
        root.into_persistent_term_owned().unwrap()
    };

    let ets = crate::ResidentEtsHashStoreVersion::new(domain.vm.clone());
    let ets = match ets.query(0xA1).unwrap().prepare_missing_insert(
        OwnedTerm::portable_small(1).unwrap(),
        vec![make_pair(1, 100)],
        0,
    ) {
        Ok(p) => p.into_version(),
        Err(_) => panic!("single insert prepares"),
    };
    let ets = match ets.query(0xB2).unwrap().prepare_missing_insert(
        OwnedTerm::portable_small(2).unwrap(),
        vec![make_pair(2, 200), make_pair(2, 300)],
        0,
    ) {
        Ok(p) => p.into_version(),
        Err(_) => panic!("bag insert prepares"),
    };

    let mut heap_young = FreshDirectInput::empty();
    heap_young.capacity = 64;
    let mut heap = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: heap_young,
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            descriptor_capacity: 4,
        },
    )
    .unwrap();
    let (single_el, out_of_range, bag_list) = {
        let mut seg_state = RegionSetSegmentState::default();
        let mut segment = heap.open_segment(&mut seg_state);
        let mut cursor = segment.open_young_cursor().unwrap().unwrap();
        let single_cands = ets.borrowed_candidates(0xA1).unwrap();
        let single_el = single_cands
            .copy_candidate_element_in_young_cursor(0, 1, true, &mut cursor)
            .unwrap()
            .unwrap();
        let out_of_range = single_cands
            .copy_candidate_element_in_young_cursor(0, 2, true, &mut cursor)
            .unwrap();
        let bag_cands = ets.borrowed_candidates(0xB2).unwrap();
        let bag_list = bag_cands
            .copy_candidate_element_in_young_cursor(0, 1, false, &mut cursor)
            .unwrap()
            .unwrap();
        cursor.commit().unwrap();
        (single_el, out_of_range, bag_list)
    };
    assert_eq!(single_el, ExecutionWord::small(100).unwrap());
    assert_eq!(out_of_range, None);
    heap.with_owner_term_ref(bag_list, |list| {
        list.with_cons(|head, tail| {
            assert_eq!(head.as_small(), Some(200));
            tail.with_cons(|head2, tail2| {
                assert_eq!(head2.as_small(), Some(300));
                assert!(tail2.is_nil());
            })
            .unwrap()
            .unwrap();
        })
        .unwrap()
        .unwrap();
    })
    .unwrap();

    // 2. ResidentPersistentTermBorrowedCandidates: key comparison + bound literal reuse
    let key_atom = Atom::known("pt_borrowed_key");
    let exact_hash = crate::exact_hash_atom(&key_atom);
    let key_atom_idx = atom_registry::intern_atom(&key_atom);
    let (literal_val, _probe) = fragments.tuple_root(&[7, 9]);
    let mutation =
        crate::ResidentPersistentTermStoreVersion::new(domain.owner.fragment_publication_domain())
            .put(
                OwnedTerm::portable_atom(key_atom.clone()),
                literal_val.into_persistent_term_owned().unwrap(),
            )
            .unwrap();
    let published_area = mutation
        .candidate_literal_area()
        .expect("the binding has an original literal area")
        .clone();
    published_area.enable_admission().unwrap();
    let pt_version = mutation.into_version().unwrap();

    let probe_word = ExecutionWord::atom(key_atom_idx.index()).unwrap();
    let cmp = pt_version
        .with_borrowed_candidates(exact_hash, |candidates| {
            assert_eq!(candidates.len(), 1);
            let mut cmp = None;
            heap.with_owner_term_ref(probe_word, |r| {
                cmp = Some(
                    candidates
                        .compare_candidate_key_bounded(
                            0,
                            &r,
                            |a| (a == &key_atom).then(|| key_atom_idx.clone()),
                            64,
                        )
                        .unwrap(),
                );
            })
            .unwrap();
            cmp
        })
        .unwrap();
    let unbound_val = {
        let mut seg_state = RegionSetSegmentState::default();
        let segment = heap.open_segment(&mut seg_state);
        pt_version
            .with_borrowed_candidates(exact_hash, |candidates| {
                candidates
                    .materialize_candidate_value(0, &segment, |a| {
                        (a == &key_atom).then(|| key_atom_idx.clone())
                    })
                    .unwrap()
            })
            .unwrap()
    };
    assert_eq!(cmp, Some(Some((true, 1))));
    assert!(unbound_val.is_none());

    // Bind the literal area once, then verify subsequent materialization returns the exact same word!
    let selected = pt_version
        .lookup(OwnedTerm::portable_atom(key_atom.clone()))
        .unwrap()
        .unwrap();
    let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
        vec![selected],
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
    )
    .unwrap();
    let bound_word = heap
        .install_prepared_same_vm_owned_term_import_batch(
            &domain.lease,
            Box::new([]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap()
        .exported_roots[0];
    let rebound_val = {
        let mut seg_state = RegionSetSegmentState::default();
        let segment = heap.open_segment(&mut seg_state);
        pt_version
            .with_borrowed_candidates(exact_hash, |candidates| {
                candidates
                    .materialize_candidate_value(0, &segment, |a| {
                        (a == &key_atom).then(|| key_atom_idx.clone())
                    })
                    .unwrap()
            })
            .unwrap()
    };
    assert_eq!(rebound_val, Some(bound_word));
    heap.close();
}

#[test]
fn selected_term_build_session_seals_inline_integer_starts_in_bounded_slices() {
    for negative in [false, true] {
        for limbs in [vec![1_u64 << 60], vec![3, 1], vec![7, 0, 4]] {
            for budget in [1, 64] {
                let mut session = SelectedTermBuildSession::with_source_root_count(1);
                session.apply_existing_source_root(0).unwrap();
                session
                    .apply_owned_integer_magnitude(negative, limbs.clone())
                    .unwrap();
                while matches!(
                    session
                        .apply_bounded(SelectedTermBuildStep::Tuple(2), budget)
                        .unwrap(),
                    SelectedTermBuildProgress::Pending { .. }
                ) {}
                let plan = loop {
                    if let (Some(plan), _) = session.finish_bounded(budget).unwrap() {
                        break plan;
                    }
                };
                let graph = semantic_graph(&plan);
                let integer_words = limbs.len() + 2;
                assert_eq!(graph.direct_words, integer_words + 3);
                assert_eq!(graph.direct_starts.len(), graph.direct_words);
                assert_eq!(
                    graph.direct_starts[0],
                    PlannedDirectStart::public(DirectStartShape::Boxed)
                );
                assert_eq!(
                    graph.direct_starts[integer_words],
                    PlannedDirectStart::public(DirectStartShape::Boxed)
                );
                assert_eq!(graph.cold_descriptors, 0);
            }
        }
    }
}
