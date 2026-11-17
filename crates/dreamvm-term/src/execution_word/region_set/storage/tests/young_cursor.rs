//! Rollback through the same owner that later constructs and collects.
use super::*;

fn owner(domain: &Domain) -> RegionSetOwner {
    let mut young = FreshDirectInput::empty();
    young.capacity = 16;
    RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young,
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([Some(cold_integer(1)), Some(cold_integer(2))]),
            descriptor_capacity: 3,
        },
    )
    .unwrap()
}

fn alloc_cold_integer(
    cursor: &mut YoungCursor<'_>,
    seed: u64,
) -> Result<ExecutionWord, YoungAllocError> {
    let ResidentDescriptorInput::Port(record) = cold_integer(seed) else {
        unreachable!()
    };
    cursor.alloc_cold_record(ColdRecord::Port(record))
}

#[test]
fn young_cursor_restores_odd_nibble_reused_and_appended_cold_slots() {
    let domain = Domain::new();
    let mut owner = owner(&domain);
    // Create a real Minor vacancy, retaining the other cold incarnation.
    let mut roots = [external_word(1)];
    owner
        .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Minor, &mut roots)
        .unwrap();
    let mut state = RegionSetSegmentState::default();
    let mut segment = owner.open_segment(&mut state);
    let tuple = build_young(&mut segment, |c| {
        c.alloc_tuple_from_slice(&[roots[0], nil_word()])
    })
    .unwrap()
    .unwrap();
    assert_eq!(
        segment.owner().core.as_ref().unwrap().descriptor.young_len % 2,
        1
    );
    let before = owner_projection_state(segment.owner());
    let (free_before, generation, stock_before) = {
        let core = segment.owner().core.as_ref().unwrap();
        (
            core.free_cold_slots.to_vec(),
            core.cold[1].generation,
            core.heap_word_stock,
        )
    };
    {
        let mut cursor = segment.open_young_cursor().unwrap().unwrap();
        let reused = alloc_cold_integer(&mut cursor, 3).unwrap();
        let appended = alloc_cold_integer(&mut cursor, 4).unwrap();
        assert!(
            matches!(reused.decode().unwrap(), DecodedExecutionWord::External(reference) if reference.owner_slot() == 2)
        );
        assert!(
            matches!(appended.decode().unwrap(), DecodedExecutionWord::External(reference) if reference.owner_slot() == 3)
        );
        assert!(matches!(
            cursor.next_cold_slot(),
            Err(YoungAllocError::OutOfSpace { .. })
        ));
        cursor.alloc_cons(reused, appended).unwrap();
        assert!(matches!(
            cursor.alloc_tuple_from_slice(&[tuple; 32]),
            Err(YoungAllocError::OutOfSpace { .. })
        ));
        // Dropping the failed cohort must leave its entire suffix vacant.
    }
    assert_eq!(owner_projection_state(segment.owner()), before);
    let core = segment.owner().core.as_ref().unwrap();
    assert_eq!(core.free_cold_slots.as_slice(), free_before);
    assert_eq!(core.cold[1].generation, generation);
    assert_eq!(core.heap_word_stock, stock_before);
    assert!(core.validate_geometry().is_ok());
    // The canonical prepared-tail consumer and Minor collector must both
    // accept this owner after rollback, preserving its original roots.
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let leaf = builder.float(5.0)?;
        builder.select_result(leaf)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([])).unwrap(),
    )
    .unwrap();
    let commit = segment
        .owner_mut()
        .install_prepared_term_build(
            &domain.lease,
            Box::new([tuple]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap();
    let tuple = commit
        .rewritten_existing_roots
        .as_ref()
        .map_or(tuple, |roots| roots[0]);
    let mut roots = [tuple, commit.exported_root];
    segment
        .owner_mut()
        .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Minor, &mut roots)
        .unwrap();
    assert!(segment.with_term_ref(roots[0], |_| ()).is_ok());
    assert!(segment.with_term_ref(roots[1], |_| ()).is_ok());
}

#[test]
fn young_cursor_panic_and_rejected_fill_cannot_publish_partial_tuple() {
    let domain = Domain::new();
    let mut owner = owner(&domain);
    let before = owner_projection_state(&owner);
    let mut state = RegionSetSegmentState::default();
    let mut segment = owner.open_segment(&mut state);
    let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut cursor = segment.open_young_cursor().unwrap().unwrap();
        cursor.alloc_float(9.0).unwrap();
        let _ = cursor.alloc_tuple_with(3, |_, index| {
            if index == 1 {
                panic!("fill incident");
            }
            Ok(nil_word())
        });
    }));
    assert!(panic.is_err());
    assert_eq!(owner_projection_state(segment.owner()), before);
    let mut cursor = segment.open_young_cursor().unwrap().unwrap();
    assert!(
        cursor
            .alloc_tuple_with(3, |_, _| Err(
                RegionSetTermBuildRejection::InvalidBuiltTerm.into()
            ))
            .is_err()
    );
    assert!(cursor.commit().is_err());
    assert_eq!(owner_projection_state(segment.owner()), before);
}

#[test]
fn young_cursor_binary_windows_keep_distinct_construction_stock_and_pressure() {
    let domain = Domain::new();
    for len in [0_usize, 1, 64, 65, 257] {
        let mut young = FreshDirectInput::empty();
        young.capacity = 128;
        let mut owner = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young,
                old: FreshDirectInput::empty(),
                resident_descriptors: Box::new([]),
                descriptor_capacity: 2,
            },
        )
        .unwrap();
        let bytes: Vec<u8> = (0..len).map(|index| index as u8).collect();
        let mut state = RegionSetSegmentState::default();
        let mut segment = owner.open_segment(&mut state);
        let mut cursor = segment.open_young_cursor().unwrap().unwrap();
        let binary = cursor.alloc_heap_binary(&bytes).unwrap();
        let report = cursor.commit().unwrap();
        let (stock, pressure) = if len <= 64 {
            (2 + len.div_ceil(8), 3 + len.div_ceil(8))
        } else {
            (8, 9)
        };
        assert_eq!(report.allocation_words, stock);
        assert_eq!(report.physical_words, pressure);
        assert_eq!(
            report.young_binary_words_added,
            if len <= 64 { 0 } else { len / 8 }
        );
        assert_eq!(segment.heap_word_observation().young_words, stock);
        let copied = segment
            .with_term_ref(binary, |term| {
                term.with_binary_bytes(|bytes| bytes.to_vec())
            })
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(copied, bytes);
        let part_len = len.min(3);
        let mut cursor = segment.open_young_cursor().unwrap().unwrap();
        let part = cursor.alloc_sub_binary(binary, 0, part_len).unwrap();
        let report = cursor.commit().unwrap();
        assert_eq!(report.allocation_words, ERL_SUB_BITS_WORDS);
        assert_eq!(report.physical_words, 3 + part_len.div_ceil(8));
        assert_eq!(report.young_binary_words_added, 0);
        assert_eq!(
            segment.heap_word_observation().young_words,
            stock + 2 + part_len.div_ceil(8)
        );
        let copied = segment
            .with_term_ref(part, |term| term.with_binary_bytes(|bytes| bytes.to_vec()))
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(copied, bytes[..part_len]);
        if len == 257 {
            let mut cursor = segment.open_young_cursor().unwrap().unwrap();
            let part = cursor.alloc_sub_binary(binary, 8, 129).unwrap();
            let report = cursor.commit().unwrap();
            assert_eq!((report.allocation_words, report.physical_words), (5, 6));
            assert_eq!(report.young_binary_words_added, 0);
            let copied = segment
                .with_term_ref(part, |term| term.with_binary_bytes(|bytes| bytes.to_vec()))
                .unwrap()
                .unwrap()
                .unwrap();
            assert_eq!(copied, bytes[8..137]);
            let mut roots = [binary, part];
            segment
                .owner_mut()
                .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Minor, &mut roots)
                .unwrap();
            let copied = segment
                .with_term_ref(roots[1], |term| {
                    term.with_binary_bytes(|bytes| bytes.to_vec())
                })
                .unwrap()
                .unwrap()
                .unwrap();
            assert_eq!(copied, bytes[8..137]);
        }
    }
}

#[test]
fn young_cursor_caught_binary_capacity_error_cannot_publish_a_private_binref() {
    let domain = Domain::new();
    let mut young = FreshDirectInput::empty();
    young.capacity = 5;
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young,
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            descriptor_capacity: 1,
        },
    )
    .unwrap();
    let before = owner_projection_state(&owner);
    let mut state = RegionSetSegmentState::default();
    let mut segment = owner.open_segment(&mut state);
    let mut cursor = segment.open_young_cursor().unwrap().unwrap();
    assert!(matches!(
        cursor.alloc_heap_binary(&[0x35; 65]),
        Err(YoungAllocError::OutOfSpace { .. })
    ));
    // Complete preflight refusal leaves no private mutation to publish, even
    // when a caller deliberately catches it and commits the empty cohort.
    let report = cursor.commit().unwrap();
    assert_eq!(
        (
            report.allocation_words,
            report.physical_words,
            report.young_binary_words_added
        ),
        (0, 0, 0)
    );
    assert_eq!(owner_projection_state(segment.owner()), before);
}

fn cursor_map_rows(owner: &RegionSetOwner, root: ExecutionWord) -> Vec<(i64, i64)> {
    owner
        .with_owner_term_ref(root, |term| {
            let mut rows = Vec::new();
            term.visit_map_entries(|key, value| {
                rows.push((key.as_small().unwrap(), value.as_small().unwrap()));
                true
            })
            .unwrap()
            .unwrap();
            rows.sort_unstable();
            rows
        })
        .unwrap()
}

#[test]
fn young_cursor_map_update_qualifies_existing_direct_values_before_publication() {
    let domain = Domain::new();
    let mut foreign = copy_destination(&domain, 16, 0);
    let mut foreign_state = RegionSetSegmentState::default();
    let foreign_word = build_young(&mut foreign.open_segment(&mut foreign_state), |cursor| {
        cursor.alloc_cons(nil_word(), nil_word())
    })
    .unwrap()
    .unwrap();
    let small = |value| ExecutionWord::small(value).unwrap();
    for invalid in [foreign_word, external_word(99)] {
        // Replacing the second value reuses the original keys tuple. Inserting
        // a third key constructs a new tuple before value rejection rolls back.
        for updated_key in [2, 3] {
            let mut owner = copy_destination(&domain, 64, 0);
            let mut state = RegionSetSegmentState::default();
            let map = build_young(&mut owner.open_segment(&mut state), |cursor| {
                let keys = cursor.alloc_tuple_from_slice(&[small(1), small(2)])?;
                cursor.alloc_flat_map(keys, 2, |_, index| Ok(small(index as i64 + 10)))
            })
            .unwrap()
            .unwrap();
            let (space, start, _) = {
                let source = LiveB5Source::open_region_set_detach(&owner).unwrap();
                let DecodedExecutionWord::Direct(reference) = map.decode().unwrap() else {
                    panic!("the source is a direct FlatMap");
                };
                source
                    .direct_coordinate(reference, RelocationWordLocation::Root(0))
                    .unwrap()
            };
            assert_eq!(space, DirectSpace::Young);
            owner.core.as_mut().unwrap().young.words[start + 3] =
                ObjectStorageWord::execution(invalid);
            let before = owner_projection_state(&owner);
            let result = build_young(&mut owner.open_segment(&mut state), |cursor| {
                cursor.update_map(false, map, &[(small(updated_key), small(99))])
            });
            assert!(
                result.is_err(),
                "an existing invalid child must be rejected"
            );
            assert_eq!(owner_projection_state(&owner), before);
        }
    }
}

#[test]
fn young_cursor_immediate_prefix_keeps_non_value_rejection() {
    let domain = Domain::new();
    let mut owner = copy_destination(&domain, 16, 0);
    let before = owner_projection_state(&owner);
    let mut state = RegionSetSegmentState::default();
    let result = build_young(&mut owner.open_segment(&mut state), |cursor| {
        cursor.alloc_tuple_from_slice(&[nil_word(), ExecutionWord::non_value()])
    });
    assert!(result.is_err());
    assert_eq!(owner_projection_state(&owner), before);
}

#[test]
fn young_cursor_map_cohorts_keep_last_values_and_reject_missing_exact_keys_atomically() {
    for size in [3, 32, 33] {
        let domain = Domain::new();
        let mut young = FreshDirectInput::empty();
        young.capacity = 8192;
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
        let original: Vec<_> = (0..size).map(|key| (key, key * 2)).collect();
        let mut roots = Vec::new();
        let index =
            map_semantic::append_canonical_direct_map(&mut owner, &domain, &mut roots, &original);
        let original_word = roots[index];
        let small = |value| ExecutionWord::small(value).unwrap();
        let before = owner_projection_state(&owner);
        let mut state = RegionSetSegmentState::default();
        let mut segment = owner.open_segment(&mut state);
        let outcome = build_young(&mut segment, |cursor| {
            cursor.update_map(
                true,
                original_word,
                &[(small(0), small(17)), (small(77), small(19))],
            )
        })
        .unwrap()
        .unwrap();
        assert_eq!(outcome, RegionSetInlineMapUpdate::ExactKeyAbsent);
        assert_eq!(owner_projection_state(segment.owner()), before);
        let outcome = build_young(&mut segment, |cursor| {
            cursor.update_map(
                false,
                original_word,
                &[
                    (small(0), small(17)),
                    (small(77), small(19)),
                    (small(77), small(23)),
                ],
            )
        })
        .unwrap()
        .unwrap();
        let RegionSetInlineMapUpdate::Updated { word } = outcome else {
            panic!("association completes");
        };
        let mut expected = original.clone();
        expected[0].1 = 17;
        expected.push((77, 23));
        assert_eq!(cursor_map_rows(segment.owner(), word), expected);
        assert_eq!(cursor_map_rows(segment.owner(), original_word), original);
        let mut roots = [original_word, word];
        segment
            .owner_mut()
            .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Minor, &mut roots)
            .unwrap();
        assert_eq!(cursor_map_rows(segment.owner(), roots[1]), expected);
    }
}

#[test]
fn young_cursor_hamt_capacity_refusal_rolls_back_for_collection_and_retry() {
    let domain = Domain::new();
    let mut young = FreshDirectInput::empty();
    young.capacity = 8192;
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
    let original: Vec<_> = (0..33).map(|key| (key, key * 2)).collect();
    let mut roots = Vec::new();
    let index =
        map_semantic::append_canonical_direct_map(&mut owner, &domain, &mut roots, &original);
    let mut map = roots[index];
    let mut state = RegionSetSegmentState::default();
    let mut segment = owner.open_segment(&mut state);
    let core = segment.owner().core.as_ref().unwrap();
    let arity = core.descriptor.young_capacity - core.descriptor.young_len - 2;
    build_young(&mut segment, |cursor| {
        cursor.alloc_tuple_with(arity, |_, _| Ok(nil_word()))
    })
    .unwrap()
    .unwrap();
    let before = owner_projection_state(segment.owner());
    let pair = [(
        ExecutionWord::small(0).unwrap(),
        ExecutionWord::small(99).unwrap(),
    )];
    assert!(
        build_young(&mut segment, |cursor| cursor.update_map(false, map, &pair))
            .unwrap()
            .is_none()
    );
    assert_eq!(owner_projection_state(segment.owner()), before);
    let mut roots = [map];
    segment
        .owner_mut()
        .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Minor, &mut roots)
        .unwrap();
    map = roots[0];
    let outcome = build_young(&mut segment, |cursor| cursor.update_map(false, map, &pair))
        .unwrap()
        .unwrap();
    let RegionSetInlineMapUpdate::Updated { word } = outcome else {
        panic!("retry completes");
    };
    let mut expected = original;
    expected[0].1 = 99;
    assert_eq!(cursor_map_rows(segment.owner(), word), expected);
}

#[test]
fn young_cursor_promotion_matches_canonical_layout_through_full_hash_collisions() {
    struct Capture<'a, 'owner> {
        source: &'a LiveB5Source<'owner>,
        rows: &'a mut Vec<(ObjectStorageWord, DirectStartMetadata)>,
    }
    impl map_allocation::DirectHamtPointSink for Capture<'_, '_> {
        fn with_source<R>(
            &self,
            read: impl FnOnce(&LiveB5Source<'_>, &RegionSetCore) -> Result<R, B5RelocationRejection>,
        ) -> Result<R, B5RelocationRejection> {
            read(self.source, self.source.core)
        }
        fn pointer(
            &self,
            index: usize,
        ) -> Result<NonNull<ObjectStorageWord>, B5RelocationRejection> {
            self.source
                .core
                .young
                .pointer(index)
                .map_err(B5RelocationRejection::Source)
        }
        fn write_word(
            &mut self,
            index: usize,
            word: ObjectStorageWord,
            metadata: DirectStartMetadata,
        ) -> Result<(), B5RelocationRejection> {
            assert_eq!(index, self.rows.len());
            self.rows.push((word, metadata));
            Ok(())
        }
    }
    let domain = Domain::new();
    let mut young = FreshDirectInput::empty();
    young.capacity = 8192;
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young,
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            descriptor_capacity: 0,
        },
    )
    .unwrap();
    let source = LiveB5Source::open(&owner).unwrap();
    for case in 0..3 {
        let entries =
            std::array::from_fn::<_, 33, _>(|index| map_allocation::DirectHamtBuildEntry {
                hash: MapKeyHash64::from_raw(match case {
                    0 => 0,
                    1 => (index as u64) << 60,
                    _ => (index as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15),
                }),
                key: ExecutionWord::small(index as i64).unwrap(),
                value: ExecutionWord::small(index as i64 * 2).unwrap(),
            });
        let route = map_allocation::prepare_direct_hamt_route(&entries).unwrap();
        let expected = map_allocation::build_direct_hamt(source.core, 0, &entries, &route).unwrap();
        let mut rows = Vec::new();
        let result = map_allocation::build_small_hamt_promotion(
            Capture {
                source: &source,
                rows: &mut rows,
            },
            &entries,
            &std::array::from_fn(|index| index),
            0,
        )
        .unwrap();
        assert_eq!(
            map_allocation::small_hamt_promotion_words(&entries),
            expected.words.len()
        );
        assert_eq!(result.word_count, expected.words.len());
        assert_eq!(result.semantic_words, expected.semantic_words);
        assert_eq!(result.root, expected.root);
        let expected_rows: Vec<_> = expected
            .words
            .iter()
            .copied()
            .zip(expected.starts.iter().copied())
            .collect();
        assert_eq!(rows, expected_rows);
    }
}

#[test]
fn young_cursor_nested_fields_build_forward_children_and_survive_collection() {
    let domain = Domain::new();
    let mut owner = owner(&domain);
    let mut state = RegionSetSegmentState::default();
    let mut segment = owner.open_segment(&mut state);
    let mut cursor = segment.open_young_cursor().unwrap().unwrap();
    let result = cursor
        .alloc_tuple_with(3, |cursor, index| match index {
            0 => cursor.alloc_tuple_with(1, |cursor, _| {
                let head = cursor.small(7)?;
                cursor.alloc_cons(head, nil_word())
            }),
            1 => cursor.alloc_heap_binary(&[9, 11, 13]),
            _ => cursor.alloc_float(7.5),
        })
        .unwrap();
    let report = cursor.commit().unwrap();
    assert_eq!(report.allocation_words, 13);
    assert_eq!(report.physical_words, 14);
    let mut roots = [result];
    segment
        .owner_mut()
        .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Minor, &mut roots)
        .unwrap();
    segment.with_term_ref(roots[0], |tuple| {
        tuple.with_tuple_element(0, |inner| {
            inner.with_tuple_element(0, |list| {
                let mut heads = Vec::new();
                assert_eq!(list.visit_list(1, |item| {
                    match item {
                        RegionSetListItem::Element(head) => heads.push(head.as_small()),
                        RegionSetListItem::ImproperTail(_) => panic!("the nested cons has a nil tail"),
                    }
                    true
                }).unwrap(),
                    RegionSetListVisit::Proper { elements: 1 });
                assert_eq!(heads, [Some(7)]);
            }).unwrap().unwrap();
        }).unwrap().unwrap();
        tuple.with_tuple_element(1, |binary| {
            assert_eq!(binary.with_binary_bytes(|bytes| bytes.to_vec()).unwrap(), Some(vec![9, 11, 13]));
        }).unwrap().unwrap();
        tuple.with_tuple_element(2, |float| {
            assert!(matches!(float.as_number().unwrap(), Some(RegionSetNumber::Float(value)) if value == 7.5));
        }).unwrap().unwrap();
    }).unwrap();
}

#[test]
fn young_cursor_caught_nested_failure_survives_later_completed_children() {
    let domain = Domain::new();
    let mut owner = owner(&domain);
    let before = owner_projection_state(&owner);
    let mut state = RegionSetSegmentState::default();
    let mut segment = owner.open_segment(&mut state);
    let mut cursor = segment.open_young_cursor().unwrap().unwrap();
    cursor
        .alloc_tuple_with(2, |cursor, index| {
            if index == 0 {
                assert!(
                    cursor
                        .alloc_tuple_with(2, |_, _| {
                            Err(RegionSetTermBuildRejection::InvalidBuiltTerm.into())
                        })
                        .is_err()
                );
                cursor.alloc_tuple_from_slice(&[nil_word()])
            } else {
                cursor.alloc_cons(nil_word(), nil_word())
            }
        })
        .unwrap();
    assert!(cursor.commit().is_err());
    assert_eq!(owner_projection_state(segment.owner()), before);
    assert!(
        segment
            .owner()
            .core
            .as_ref()
            .unwrap()
            .validate_geometry()
            .is_ok()
    );
}

fn persistent_from_fragment(fragment: SealedUniqueFragment) -> PersistentRoot {
    let shared = fragment.into_shared().unwrap();
    PersistentRoot::from_fragment_group(shared.publish_roots().unwrap(), 0).unwrap()
}

fn copy_destination(domain: &Domain, words: usize, slots: usize) -> RegionSetOwner {
    let mut young = FreshDirectInput::empty();
    young.capacity = words;
    RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young,
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            descriptor_capacity: slots,
        },
    )
    .unwrap()
}

fn assert_persistent_cursor_copy(domain: &Domain, source: &PersistentRoot) {
    let prepared = crate::OwnedTerm::prepare_same_vm_process_import_batch(
        vec![source.clone().into_persistent_term_owned().unwrap()],
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
    )
    .unwrap();
    let mut baseline = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let expected = baseline
        .install_prepared_same_vm_owned_term_import_batch(
            &domain.lease,
            Box::new([]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap()
        .exported_roots[0];
    let mut owner = copy_destination(domain, 32_768, 2_048);
    let mut state = RegionSetSegmentState::default();
    let copied = {
        let mut segment = owner.open_segment(&mut state);
        build_young(&mut segment, |cursor| cursor.copy_persistent_root(source))
            .unwrap()
            .unwrap()
    };
    assert_heap_stock_matches_census(&owner);
    let mut roots = [copied];
    for kind in [
        None,
        Some(RegionSetCollectionKind::Minor),
        Some(RegionSetCollectionKind::Full),
    ] {
        if let Some(kind) = kind {
            owner
                .compact_stopped_roots(&domain.lease, kind, &mut roots)
                .unwrap();
            assert_heap_stock_matches_census(&owner);
        }
        let equal = owner
            .with_owner_term_ref(roots[0], |actual| {
                baseline
                    .with_owner_term_ref(expected, |expected| actual.exact_equal(&expected))
                    .unwrap()
                    .unwrap()
            })
            .unwrap();
        assert!(
            equal,
            "cursor copy must match the canonical immutable import"
        );
    }
    baseline.close();
    owner.close();
}

#[test]
fn young_cursor_persistent_cold_and_structural_copies_match_the_canonical_import() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let (resource, _, _) = resource_fixture(None);
    let sources = [
        fragments.sealed_alias_numeric_graph(),
        fragments.sealed_local_identity_graph(),
        fragments.sealed_external_identity_graph().0,
        fragments.sealed_fun_with_aliased_tuple().0,
        fragments.sealed_native_record_graph(),
        fragments.sealed_inline_binary(
            ObjectKind::BitBinary,
            511,
            &[u64::MAX; 7]
                .into_iter()
                .chain([u64::MAX << 1])
                .collect::<Vec<_>>(),
        ),
        fragments.sealed_resource(resource, 1),
        fragments.sealed_magic(
            domain.vm.mint_ref([13, 17, 19]).unwrap(),
            MagicPayload::new(Arc::new(7_u64)),
            1,
        ),
        fragments.sealed_deep_cons_chain(1_024),
    ];
    for source in sources {
        assert_persistent_cursor_copy(&domain, &persistent_from_fragment(source));
    }
    let binary = fragments.leased_binary_root(
        BinaryStorage::ordinary(Arc::from(vec![0xa5; 192])),
        ObjectKind::BitBinary,
        513,
        3,
    );
    assert_persistent_cursor_copy(&domain, &binary);
}

#[test]
fn young_cursor_persistent_flat_and_hamt_maps_keep_typed_private_children() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    for len in [0, 1, 32, 33, 65] {
        let pairs = (0..len)
            .rev()
            .map(|key| (persistent_small(key), persistent_small(key * 7)))
            .collect();
        let store = Arc::new(
            PersistentMapStore::from_hamt_pairs_last_wins(domain.vm.clone(), pairs).unwrap(),
        );
        let root =
            PersistentRoot::from_nested_store_edge(PersistentNestedStoreEdge::from_shared(store));
        assert_persistent_cursor_copy(&domain, &root);
    }
    let pairs = (0..65).map(|key| (key, key * 11)).collect::<Vec<_>>();
    assert_persistent_cursor_copy(
        &domain,
        &persistent_from_fragment(fragments.sealed_hamt_map(&pairs).0),
    );
}

#[test]
fn young_cursor_ets_bucket_lifts_object_tuple_and_total_word_caps() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let (row, _) = fragments.tuple_root(&(0..65).collect::<Vec<_>>());
    let objects = (0..17)
        .map(|_| row.clone().into_persistent_term_owned().unwrap())
        .collect();
    let empty = crate::ResidentEtsHashStoreVersion::new(domain.vm.clone());
    let key = persistent_small(1).into_persistent_term_owned().unwrap();
    let store = empty
        .query(0x84)
        .unwrap()
        .prepare_missing_insert(key, objects, 0)
        .unwrap_or_else(|_| panic!("the source bucket must prepare"))
        .into_version();
    let candidates = store.borrowed_candidates(0x84).unwrap();
    let mut owner = copy_destination(&domain, 2_048, 0);
    let mut state = RegionSetSegmentState::default();
    let list = {
        let mut segment = owner.open_segment(&mut state);
        build_young(&mut segment, |cursor| {
            candidates.copy_candidate_bucket_in_young_cursor(0, cursor)
        })
        .unwrap()
        .unwrap()
    };
    assert_heap_stock_matches_census(&owner);
    let mut roots = [list];
    owner
        .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Minor, &mut roots)
        .unwrap();
    let mut current = roots[0];
    for _ in 0..17 {
        let (head, tail) = owner
            .with_owner_term_ref(current, |term| term.cons_words())
            .unwrap()
            .unwrap()
            .unwrap();
        owner
            .with_owner_term_ref(head, |tuple| {
                assert_eq!(tuple.tuple_arity().unwrap(), Some(65));
                assert_eq!(
                    tuple.tuple_element_word(64).unwrap(),
                    Some(ExecutionWord::small(64).unwrap())
                );
            })
            .unwrap();
        current = tail;
    }
    assert_eq!(current, ExecutionWord::nil());
    owner.close();
}

#[test]
fn young_cursor_persistent_copy_failure_keeps_fresh_chain_unpublished() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let source = persistent_from_fragment(fragments.sealed_deep_cons_chain(20));
    let mut owner = copy_destination(&domain, 16, 2);
    let before = owner_projection_state(&owner);
    let mut state = RegionSetSegmentState::default();
    {
        let mut segment = owner.open_segment(&mut state);
        let mut cursor = segment.open_young_cursor().unwrap().unwrap();
        assert!(matches!(
            cursor.copy_persistent_root(&source),
            Err(YoungAllocError::OutOfSpace { .. })
        ));
        alloc_cold_integer(&mut cursor, 1).unwrap();
        assert!(cursor.commit().is_err());
        assert_eq!(owner_projection_state(segment.owner()), before);
    }
    owner
        .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Minor, &mut [])
        .unwrap();
    let foreign_domain = Domain::new();
    let mut foreign = copy_destination(&foreign_domain, 64, 2);
    let mut state = RegionSetSegmentState::default();
    let mut segment = foreign.open_segment(&mut state);
    let before = owner_projection_state(segment.owner());
    assert!(build_young(&mut segment, |cursor| cursor.copy_persistent_root(&source)).is_err());
    assert_eq!(owner_projection_state(segment.owner()), before);
}

#[test]
fn young_cursor_persistent_copy_handles_deep_fun_and_native_nesting_iteratively() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    for source in [
        fragments.sealed_nested_fun_chain(1_024).0,
        fragments.sealed_native_record_chain(1_024),
    ] {
        assert_persistent_cursor_copy(&domain, &persistent_from_fragment(source));
    }
}

#[test]
fn young_cursor_measured_cold_admission_grows_empty_and_full_directories() {
    let domain = Domain::new();
    let mut owner = copy_destination(&domain, 16, 0);
    let mut state = RegionSetSegmentState::default();
    let mut segment = owner.open_segment(&mut state);
    assert!(segment.reserve_cold_slots(1).unwrap());
    let first = build_young(&mut segment, |cursor| alloc_cold_integer(cursor, 1))
        .unwrap()
        .unwrap();
    let generation = segment.owner().core.as_ref().unwrap().cold[0].generation;
    let before = segment.owner().heap_word_observation();
    assert!(segment.reserve_cold_slots(1).unwrap());
    assert_eq!(segment.owner().heap_word_observation(), before);
    assert_eq!(
        segment.owner().core.as_ref().unwrap().cold[0].generation,
        generation
    );
    let second = build_young(&mut segment, |cursor| alloc_cold_integer(cursor, 2))
        .unwrap()
        .unwrap();
    assert_eq!(segment.owner().core.as_ref().unwrap().cold.len(), 2);
    let retired_generation = segment.owner().core.as_ref().unwrap().cold[1].generation;
    let mut roots = [first];
    segment
        .owner_mut()
        .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Minor, &mut roots)
        .unwrap();
    let directory_capacity = segment
        .owner()
        .core
        .as_ref()
        .unwrap()
        .descriptor
        .cold_capacity;
    assert_eq!(
        segment.owner().core.as_ref().unwrap().free_cold_slots.len(),
        1
    );
    assert!(segment.reserve_cold_slots(1).unwrap());
    assert_eq!(
        segment
            .owner()
            .core
            .as_ref()
            .unwrap()
            .descriptor
            .cold_capacity,
        directory_capacity
    );
    let third = build_young(&mut segment, |cursor| alloc_cold_integer(cursor, 3))
        .unwrap()
        .unwrap();
    segment
        .with_term_ref(roots[0], |term| {
            assert_eq!(term.as_port().unwrap().map(|p| p.id()), Some(1))
        })
        .unwrap();
    segment
        .with_term_ref(third, |term| {
            assert_eq!(term.as_port().unwrap().map(|p| p.id()), Some(3))
        })
        .unwrap();
    let (DecodedExecutionWord::External(old), DecodedExecutionWord::External(new)) =
        (second.decode().unwrap(), third.decode().unwrap())
    else {
        panic!("boxed integers use cold seats");
    };
    assert_eq!(old.owner_slot(), new.owner_slot());
    assert_ne!(
        segment.owner().core.as_ref().unwrap().cold[1].generation,
        retired_generation
    );
    // Inert words carry no generation or retained-root authority. The typed
    // seat generation advances when the discarded value is actually reclaimed.
}

struct CursorBuildEvents<'a>(std::vec::IntoIter<YoungBuildEvent<'a>>);
impl YoungBuildSource for CursorBuildEvents<'_> {
    fn next(&mut self, _: u32) -> Result<YoungBuildEvent<'_>, YoungAllocError> {
        self.0
            .next()
            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm.into())
    }
}

#[test]
fn young_cursor_decoded_identities_reject_foreign_internal_carriers_atomically() {
    let domain = Domain::new();
    let foreign = Domain::new();
    for (identity, expected) in [
        (
            YoungBuildIdentity::Pid(foreign.vm.mint_pid(1, 2).unwrap()),
            RegionSetTermBuildRejection::PidIdentity,
        ),
        (
            YoungBuildIdentity::Port(foreign.vm.mint_port(3).unwrap()),
            RegionSetTermBuildRejection::PortIdentity,
        ),
        (
            YoungBuildIdentity::Reference(foreign.vm.mint_ref([1, 2, 3]).unwrap()),
            RegionSetTermBuildRejection::RefIdentity,
        ),
    ] {
        let mut owner = owner(&domain);
        let mut state = RegionSetSegmentState::default();
        let mut segment = owner.open_segment(&mut state);
        assert!(segment.reserve_cold_slots(2).unwrap());
        let before = owner_projection_state(segment.owner());
        let mut events = CursorBuildEvents(
            vec![
                YoungBuildEvent::Tuple(2),
                YoungBuildEvent::Float(3.0),
                YoungBuildEvent::Identity(&identity),
            ]
            .into_iter(),
        );
        assert!(matches!(
            build_young(&mut segment, |cursor| cursor.build_from_source(&mut events)),
            Err(error) if error == expected
        ));
        assert_eq!(owner_projection_state(segment.owner()), before);
        assert!(
            segment
                .owner()
                .core
                .as_ref()
                .unwrap()
                .validate_geometry()
                .is_ok()
        );
    }
}

fn decoded_small_map_events(pairs: usize) -> CursorBuildEvents<'static> {
    let mut events = vec![YoungBuildEvent::Map(pairs)];
    for key in (0..pairs).rev() {
        events.push(YoungBuildEvent::Small(key as i64));
        events.push(YoungBuildEvent::Small(key as i64 * 2));
    }
    CursorBuildEvents(events.into_iter())
}

#[test]
fn young_cursor_decoded_maps_keep_private_routes_and_survive_collection() {
    for pairs in [0, 1, 32, 33, 128] {
        let domain = Domain::new();
        let mut young = FreshDirectInput::empty();
        young.capacity = 4096;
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
        let mut state = RegionSetSegmentState::default();
        let mut segment = owner.open_segment(&mut state);
        let word = build_young(&mut segment, |cursor| {
            cursor.build_from_source(&mut decoded_small_map_events(pairs))
        })
        .unwrap()
        .unwrap();
        let expected: Vec<_> = (0..pairs).map(|key| (key as i64, key as i64 * 2)).collect();
        assert_eq!(cursor_map_rows(segment.owner(), word), expected);
        let mut roots = [word];
        for kind in [
            RegionSetCollectionKind::Minor,
            RegionSetCollectionKind::Full,
        ] {
            segment
                .owner_mut()
                .compact_stopped_roots(&domain.lease, kind, &mut roots)
                .unwrap();
            assert_eq!(cursor_map_rows(segment.owner(), roots[0]), expected);
            assert!(
                segment
                    .owner()
                    .core
                    .as_ref()
                    .unwrap()
                    .validate_geometry()
                    .is_ok()
            );
        }
    }
}

#[test]
fn young_cursor_decoded_map_route_capacity_miss_rolls_back_final_leaves() {
    let domain = Domain::new();
    let mut young = FreshDirectInput::empty();
    // Exact leaf capacity leaves no room for the first inner routing node.
    young.capacity = 66;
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
    let before = owner_projection_state(&owner);
    let mut state = RegionSetSegmentState::default();
    let mut segment = owner.open_segment(&mut state);
    assert!(
        build_young(&mut segment, |cursor| {
            cursor.build_from_source(&mut decoded_small_map_events(33))
        })
        .unwrap()
        .is_none()
    );
    assert_eq!(owner_projection_state(segment.owner()), before);
    assert!(
        segment
            .owner()
            .core
            .as_ref()
            .unwrap()
            .validate_geometry()
            .is_ok()
    );
    assert!(
        build_young(&mut segment, |cursor| cursor
            .alloc_cons(nil_word(), nil_word()))
        .unwrap()
        .is_some()
    );
}

fn cursor_map_small_value(owner: &RegionSetOwner, map: ExecutionWord, key: ExecutionWord) -> i64 {
    owner
        .with_owner_term_ref_pair(map, key, |map, key| {
            let super::super::inline_exact::RegionSetInlineMapQuery::Present(Some(word)) = map
                .exact_map_query_bounded(
                    super::super::inline_exact::RegionSetInlineMapKey::Resident(&key),
                )
            else {
                panic!("the completed map retains the exact key");
            };
            let DecodedExecutionWord::Small(value) = word.decode().unwrap() else {
                panic!("the selected value is a Small");
            };
            value
        })
        .unwrap()
}

#[test]
fn young_cursor_flat_compound_keys_keep_identity_and_semantics_through_promotion() {
    let domain = Domain::new();
    let mut owner = copy_destination(&domain, 8192, 0);
    let mut state = RegionSetSegmentState::default();
    let mut segment = owner.open_segment(&mut state);
    let small = |value| ExecutionWord::small(value).unwrap();
    let (original, binary, equal_binary, tuple, equal_tuple, missing) =
        build_young(&mut segment, |cursor| {
            let binary = cursor.alloc_heap_binary(b"id")?;
            let equal_binary = cursor.alloc_heap_binary(b"id")?;
            let tuple = cursor.alloc_tuple_from_slice(&[small(3), small(5)])?;
            let equal_tuple = cursor.alloc_tuple_from_slice(&[small(3), small(5)])?;
            let missing = cursor.alloc_heap_binary(b"name")?;
            let keys = cursor.alloc_tuple_from_slice(&[tuple, binary])?;
            let map = cursor.alloc_flat_map(keys, 2, |_, index| Ok(small(index as i64)))?;
            Ok((map, binary, equal_binary, tuple, equal_tuple, missing))
        })
        .unwrap()
        .unwrap();
    assert_ne!(binary, equal_binary);
    assert_ne!(tuple, equal_tuple);
    let before = owner_projection_state(segment.owner());
    let missing_result = build_young(&mut segment, |cursor| {
        cursor.update_map(
            true,
            original,
            &[(equal_binary, small(9)), (missing, small(11))],
        )
    })
    .unwrap()
    .unwrap();
    assert_eq!(missing_result, RegionSetInlineMapUpdate::ExactKeyAbsent);
    assert_eq!(owner_projection_state(segment.owner()), before);
    let no_op = build_young(&mut segment, |cursor| {
        cursor.update_map(
            true,
            original,
            &[(equal_binary, small(1)), (equal_tuple, small(0))],
        )
    })
    .unwrap()
    .unwrap();
    assert_eq!(no_op, RegionSetInlineMapUpdate::Updated { word: original });
    assert_eq!(owner_projection_state(segment.owner()), before);
    let updated = build_young(&mut segment, |cursor| {
        cursor.update_map(
            true,
            original,
            &[(equal_binary, small(9)), (equal_tuple, small(7))],
        )
    })
    .unwrap()
    .unwrap();
    let RegionSetInlineMapUpdate::Updated { word: updated } = updated else {
        panic!()
    };
    assert_eq!(cursor_map_small_value(segment.owner(), updated, binary), 9);
    assert_eq!(cursor_map_small_value(segment.owner(), updated, tuple), 7);
    assert_eq!(cursor_map_small_value(segment.owner(), original, binary), 1);
    let pairs: Vec<_> = (0..31).map(|key| (small(key), small(key))).collect();
    let promoted = build_young(&mut segment, |cursor| {
        cursor.update_map(false, updated, &pairs)
    })
    .unwrap()
    .unwrap();
    let RegionSetInlineMapUpdate::Updated { word: promoted } = promoted else {
        panic!()
    };
    assert_eq!(
        cursor_map_small_value(segment.owner(), promoted, equal_binary),
        9
    );
    assert_eq!(
        cursor_map_small_value(segment.owner(), promoted, equal_tuple),
        7
    );
    let mut roots = [original, promoted, equal_binary, equal_tuple];
    segment
        .owner_mut()
        .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Minor, &mut roots)
        .unwrap();
    assert_eq!(
        cursor_map_small_value(segment.owner(), roots[1], roots[2]),
        9
    );
    assert_eq!(
        cursor_map_small_value(segment.owner(), roots[1], roots[3]),
        7
    );
}

#[test]
fn young_cursor_flat_binary_comparison_budget_refuses_without_publication() {
    let domain = Domain::new();
    let mut owner = copy_destination(&domain, 64, 4);
    let mut state = RegionSetSegmentState::default();
    let mut segment = owner.open_segment(&mut state);
    let bytes = vec![0x5a; 40_000];
    let (map, other) = build_young(&mut segment, |cursor| {
        let binary = cursor.alloc_heap_binary(&bytes)?;
        let other = cursor.alloc_heap_binary(&bytes)?;
        let keys = cursor.alloc_tuple_from_slice(&[binary])?;
        let map = cursor.alloc_flat_map(keys, 1, |_, _| Ok(nil_word()))?;
        Ok((map, other))
    })
    .unwrap()
    .unwrap();
    let before = owner_projection_state(segment.owner());
    assert!(matches!(
        build_young(&mut segment, |cursor| {
            cursor.update_map(false, map, &[(other, ExecutionWord::small(19).unwrap())])
        }),
        Err(RegionSetTermBuildRejection::InvalidBuiltTerm)
    ));
    assert_eq!(owner_projection_state(segment.owner()), before);
    assert!(
        segment
            .owner()
            .core
            .as_ref()
            .unwrap()
            .validate_geometry()
            .is_ok()
    );
}

#[test]
fn young_cursor_flat_compound_literal_keys_keep_the_original_area() {
    let domain = Domain::new();
    let input = EtfTerm::Map(vec![
        (
            EtfTerm::Tuple(vec![EtfTerm::SmallInteger(3), EtfTerm::SmallInteger(5)]),
            EtfTerm::SmallInteger(7),
        ),
        (EtfTerm::Binary(b"id".to_vec()), EtfTerm::SmallInteger(9)),
    ]);
    let qualification = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&input)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    qualification
        .resident_literal_area()
        .unwrap()
        .enable_admission()
        .unwrap();
    let mut owner = copy_destination(&domain, 256, 4);
    let installed = owner
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([]),
            prepare_module_literal_batch(&qualification, &[0], &domain.lease),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let original = installed.exported_roots[0];
    assert!(matches!(
        original.decode(),
        Ok(DecodedExecutionWord::External(_))
    ));
    let mut state = RegionSetSegmentState::default();
    let mut segment = owner.open_segment(&mut state);
    let small = |value| ExecutionWord::small(value).unwrap();
    let (binary, tuple) = build_young(&mut segment, |cursor| {
        Ok((
            cursor.alloc_heap_binary(b"id")?,
            cursor.alloc_tuple_from_slice(&[small(3), small(5)])?,
        ))
    })
    .unwrap()
    .unwrap();
    let updated = build_young(&mut segment, |cursor| {
        cursor.update_map(true, original, &[(binary, small(17)), (tuple, small(19))])
    })
    .unwrap()
    .unwrap();
    let RegionSetInlineMapUpdate::Updated { word } = updated else {
        panic!()
    };
    assert_eq!(cursor_map_small_value(segment.owner(), word, binary), 17);
    assert_eq!(cursor_map_small_value(segment.owner(), word, tuple), 19);
    assert_eq!(cursor_map_small_value(segment.owner(), original, binary), 9);
    assert_eq!(cursor_map_small_value(segment.owner(), original, tuple), 7);
}

#[test]
fn young_cursor_flat_promotion_retains_the_cohort_comparison_debit() {
    let domain = Domain::new();
    let mut owner = copy_destination(&domain, 8192, 0);
    let mut roots = Vec::new();
    let original: Vec<_> = (0..32).map(|key| (key, key)).collect();
    let index =
        map_semantic::append_canonical_direct_map(&mut owner, &domain, &mut roots, &original);
    let map = roots[index];
    let small = |value| ExecutionWord::small(value).unwrap();
    // Flat validation and these no-ops fit. Promotion must keep their debit
    // when admitting hashes and canonical order for the final new key.
    let mut pairs = vec![(small(0), small(0)); 4000];
    pairs.push((small(32), small(99)));
    let before = owner_projection_state(&owner);
    let mut state = RegionSetSegmentState::default();
    let mut segment = owner.open_segment(&mut state);
    assert!(matches!(
        build_young(&mut segment, |cursor| {
            cursor.update_map(false, map, &pairs)
        }),
        Err(RegionSetTermBuildRejection::InvalidBuiltTerm)
    ));
    assert_eq!(owner_projection_state(segment.owner()), before);
    let promoted = build_young(&mut segment, |cursor| {
        cursor.update_map(false, map, &pairs[4000..])
    })
    .unwrap()
    .unwrap();
    let RegionSetInlineMapUpdate::Updated { word } = promoted else {
        panic!()
    };
    assert_eq!(cursor_map_small_value(segment.owner(), word, small(32)), 99);
}

#[test]
fn young_cursor_bind_or_reuse_module_literal_word_binds_reuses_and_rolls_back() {
    let domain = Domain::new();
    let alpha = Atom::known("alpha");
    let beta = Atom::known("beta");
    let atom_a = EtfTerm::Atom(alpha.clone());
    let atom_b = EtfTerm::Atom(beta);
    let key_a = ExecutionWord::atom(atom_registry::intern_atom(&alpha).index()).unwrap();
    let input = EtfTerm::Map(vec![
        (atom_a, EtfTerm::SmallInteger(1)),
        (atom_b, EtfTerm::SmallInteger(2)),
    ]);
    let qualification = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&input)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let selection = qualification
        .select_role(&qualification.roles()[0])
        .unwrap();
    let small = |value| ExecutionWord::small(value).unwrap();

    // Prepared (admission not yet enabled) area is refused cleanly.
    {
        let mut owner = copy_destination(&domain, 256, 4);
        let before = owner_projection_state(&owner);
        let mut state = RegionSetSegmentState::default();
        let mut segment = owner.open_segment(&mut state);
        let mut cursor = segment.open_young_cursor().unwrap().unwrap();
        let err = cursor
            .bind_or_reuse_module_literal_word(&selection)
            .unwrap_err();
        assert!(matches!(
            err,
            YoungAllocError::Rejected(RegionSetTermBuildRejection::InvalidBuiltTerm)
        ));
        drop(cursor);
        assert_eq!(owner_projection_state(segment.owner()), before);
    }

    qualification
        .resident_literal_area()
        .unwrap()
        .enable_admission()
        .unwrap();

    // Uncommitted YoungCursor drop rolls back both cold slot and literal_area_slots.
    {
        let mut owner = copy_destination(&domain, 256, 4);
        let before = owner_projection_state(&owner);
        {
            let mut state = RegionSetSegmentState::default();
            let mut segment = owner.open_segment(&mut state);
            let mut cursor = segment.open_young_cursor().unwrap().unwrap();
            let bound = cursor
                .bind_or_reuse_module_literal_word(&selection)
                .unwrap();
            assert!(matches!(
                bound.decode(),
                Ok(DecodedExecutionWord::External(_))
            ));
            // drop cursor without commit_in_place
        }
        let core = owner.core.as_ref().unwrap();
        assert_eq!(core.descriptor, before.descriptor);
        assert!(core.free_cold_slots.is_empty());
        assert!(core.literal_area_slots.is_empty());
        assert!(core.validate_geometry().is_ok());
        assert!(owner.reused_module_literal_word(&selection).is_none());

        // With literal_area_slots capacity already present, uncommitted drop preserves
        // the complete projection state bitwise.
        let second_before = owner_projection_state(&owner);
        {
            let mut state = RegionSetSegmentState::default();
            let mut segment = owner.open_segment(&mut state);
            let mut cursor = segment.open_young_cursor().unwrap().unwrap();
            let _ = cursor
                .bind_or_reuse_module_literal_word(&selection)
                .unwrap();
        }
        assert_eq!(owner_projection_state(&owner), second_before);
    }

    // First touch binds 1 cold slot, updates the map in the SAME cursor, and
    // subsequent calls in both the same and a later cursor reuse that slot.
    {
        let mut owner = copy_destination(&domain, 256, 4);
        let mut state = RegionSetSegmentState::default();
        let mut segment = owner.open_segment(&mut state);
        let (first_bound, second_bound, updated) = build_young(&mut segment, |cursor| {
            let first = cursor.bind_or_reuse_module_literal_word(&selection)?;
            let second = cursor.bind_or_reuse_module_literal_word(&selection)?;
            let updated = cursor.update_map(true, first, &[(key_a, small(99))])?;
            Ok((first, second, updated))
        })
        .unwrap()
        .unwrap();
        assert_eq!(first_bound, second_bound);
        assert_eq!(
            segment
                .owner()
                .core
                .as_ref()
                .unwrap()
                .literal_area_slots
                .len(),
            1
        );
        let RegionSetInlineMapUpdate::Updated { word } = updated else {
            panic!();
        };
        assert_eq!(cursor_map_small_value(segment.owner(), word, key_a), 99);

        let third_bound = build_young(&mut segment, |cursor| {
            cursor.bind_or_reuse_module_literal_word(&selection)
        })
        .unwrap()
        .unwrap();
        assert_eq!(third_bound, first_bound);
        assert_eq!(
            segment
                .owner()
                .core
                .as_ref()
                .unwrap()
                .literal_area_slots
                .len(),
            1
        );
    }

    // Full cold table returns OutOfSpace { needed_words: 1 } so callers trigger NeedCapacity.
    {
        let mut owner = copy_destination(&domain, 256, 0);
        let mut state = RegionSetSegmentState::default();
        let mut segment = owner.open_segment(&mut state);
        let mut cursor = segment.open_young_cursor().unwrap().unwrap();
        let err = cursor
            .bind_or_reuse_module_literal_word(&selection)
            .unwrap_err();
        assert!(matches!(
            err,
            YoungAllocError::OutOfSpace { needed_words: 1 }
        ));
    }

    // Retiring (closed admission) area refuses fresh binding.
    qualification
        .resident_literal_area()
        .unwrap()
        .close_admission();
    {
        let mut owner = copy_destination(&domain, 256, 4);
        let before = owner_projection_state(&owner);
        let mut state = RegionSetSegmentState::default();
        let mut segment = owner.open_segment(&mut state);
        let mut cursor = segment.open_young_cursor().unwrap().unwrap();
        let err = cursor
            .bind_or_reuse_module_literal_word(&selection)
            .unwrap_err();
        assert!(matches!(
            err,
            YoungAllocError::Rejected(RegionSetTermBuildRejection::InvalidBuiltTerm)
        ));
        drop(cursor);
        assert_eq!(owner_projection_state(segment.owner()), before);
    }
}

#[test]
fn young_cursor_direct_float_payload_is_a_raw_leaf_through_copy_and_gc() {
    fn empty(domain: &Domain) -> RegionSetOwner {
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
    let domain = Domain::new();
    // These finite bits would be a dangling Direct pointer as an execution word.
    for bits in [0x1000, 0, (-0.0_f64).to_bits(), f64::MAX.to_bits()] {
        let mut sender = empty(&domain);
        let word = {
            let mut state = RegionSetSegmentState::default();
            let mut segment = sender.open_segment(&mut state);
            let mut cursor = segment.open_young_cursor().unwrap().unwrap();
            let word = cursor.alloc_float(f64::from_bits(bits)).unwrap();
            let report = cursor.commit().unwrap();
            assert_eq!(report.allocation_words, 2);
            assert_eq!(report.physical_words, 2);
            word
        };
        let observe = |owner: &RegionSetOwner, word| {
            owner.with_owner_term_ref(word, |term| {
                assert!(matches!(term.as_number().unwrap(), Some(RegionSetNumber::Float(value)) if value.to_bits() == bits));
                assert_eq!(term.flat_copy_words(), Ok(2));
            }).unwrap();
            assert_eq!(owner.core.as_ref().unwrap().descriptor.cold_len, 0);
        };
        observe(&sender, word);
        sender
            .visit_prepared_payload_refs(word, false, &mut |_| {
                panic!("raw float payloads do not contain reference events")
            })
            .unwrap();

        let fragment = sender
            .detach_fragment_root_batch_for_test(&domain.lease, &[word])
            .result
            .unwrap()
            .fragment;
        let target = empty(&domain);
        let transit = target
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let imported = target
            .install_fragment_copy(&domain.lease, Box::new([]), transit)
            .unwrap_or_else(|failure| panic!("raw float Fragment import: {:?}", failure.rejection));
        observe(&imported.owner, imported.exported_roots[0]);
        assert_eq!(
            imported.owner.core.as_ref().unwrap().descriptor.young_len,
            2
        );
        let mut receiver = empty(&domain);
        let copied = receiver
            .with_prepared_resident_message_copy(
                &sender,
                &domain.lease,
                &[word],
                RegionSetFragmentInstallVHeapBase::default(),
                None,
                |loan| {
                    loan.expect("a direct float fits without a cold seat")
                        .commit()
                        .unwrap()
                },
            )
            .unwrap();
        assert_eq!(copied.constructed_words, 2);
        assert_eq!(copied.allocation_words, 2);
        let mut roots = [copied.exported_root];
        for kind in [
            RegionSetCollectionKind::Minor,
            RegionSetCollectionKind::Full,
        ] {
            receiver
                .compact_stopped_roots(&domain.lease, kind, &mut roots)
                .unwrap();
            observe(&receiver, roots[0]);
        }
    }
}

#[test]
fn young_cursor_local_ref_raw_payload_preserves_exact_length_through_gc() {
    let domain = Domain::new();
    for ids in [
        vec![8],
        vec![8, 0],
        vec![8, 0, 0],
        vec![8, 0, 0, u32::MAX],
        vec![8, 0, 0, u32::MAX, u32::MAX],
        vec![8, 1 << 17, 0],
    ] {
        let identity = if ids[1..].first().is_some_and(|word| *word == 1 << 17) {
            // An ordinary shell after failed magic recovery has no payload.
            Ref::from_internal(domain.vm.clone(), &ids)
        } else {
            domain.vm.mint_ref_words(&ids).unwrap()
        };
        let mut owner = copy_destination(&domain, 32, 0);
        let root = {
            let mut state = RegionSetSegmentState::default();
            let mut segment = owner.open_segment(&mut state);
            let event_identity = YoungBuildIdentity::Reference(identity.clone());
            let mut events =
                CursorBuildEvents(vec![YoungBuildEvent::Identity(&event_identity)].into_iter());
            build_young(&mut segment, |cursor| cursor.build_from_source(&mut events))
                .unwrap()
                .unwrap()
        };
        let semantic_words = identity.beam_heap_words() as usize;
        assert_eq!(
            owner.generation_word_lens().0,
            if ids.len() > 3 { 4 } else { 3 }
        );
        assert_eq!(owner.heap_word_observation().young_words, semantic_words);
        assert_eq!(owner.core.as_ref().unwrap().cold.len(), 0);
        let mut roots = [root];
        for kind in [
            RegionSetCollectionKind::Minor,
            RegionSetCollectionKind::Full,
        ] {
            owner
                .with_owner_term_ref(roots[0], |term| {
                    assert_eq!(term.class().unwrap(), LexicalTermClass::Reference);
                    term.with_ordinary_ref(|reference| {
                        assert_eq!(reference.ids(), ids.as_slice());
                        assert_eq!(reference, &identity);
                    })
                    .unwrap()
                    .unwrap();
                    assert!(term.exact_equal(&term).unwrap());
                })
                .unwrap();
            assert_heap_stock_matches_census(&owner);
            owner
                .compact_stopped_roots(&domain.lease, kind, &mut roots)
                .unwrap();
        }
        owner
            .with_owner_term_ref(roots[0], |term| {
                term.with_ordinary_ref(|reference| assert_eq!(reference.ids(), ids.as_slice()))
                    .unwrap()
                    .unwrap();
            })
            .unwrap();
        assert_heap_stock_matches_census(&owner);
        owner.close();
    }
}

#[test]
fn local_ref_builders_and_peer_copy_use_direct_scalar_leaves() {
    let domain = Domain::new();
    for ids in [vec![8, 0, 0, u32::MAX], vec![8, 0, 0, 0, 0]] {
        let identity = domain.vm.mint_ref_words(&ids).unwrap();
        let semantic_words = identity.beam_heap_words() as usize;
        let direct_words = if ids.len() > 3 { 4 } else { 3 };
        for capacity in [0, 32] {
            for tuple in [false, true] {
                let mut sender = copy_destination(&domain, capacity, 0);
                let plan = PreparedTermBuildPlan::build(0, |builder, _| {
                    let reference = builder.reference(identity.clone())?;
                    let result = if tuple {
                        builder.tuple(&[reference, reference])?
                    } else {
                        reference
                    };
                    builder.select_result(result)
                })
                .unwrap()
                .prepare_same_vm_process_term_build(
                    |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                    TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                )
                .unwrap();
                let commit = sender
                    .install_prepared_term_build(
                        &domain.lease,
                        Box::new([]),
                        RegionSetFragmentInstallVHeapBase::default(),
                        plan,
                    )
                    .unwrap_or_else(|error| {
                        panic!(
                            "reference length {} capacity {capacity} tuple {tuple}: {error:?}",
                            ids.len()
                        )
                    });
                let root = commit.exported_root;
                assert_eq!(sender.core.as_ref().unwrap().cold.len(), 0);
                assert_eq!(
                    commit.constructed_words,
                    direct_words + if tuple { 3 } else { 0 }
                );
                assert_eq!(
                    sender.generation_word_lens().0,
                    direct_words + if tuple { 3 } else { 0 }
                );
                let expected_copy = if tuple {
                    3 + 2 * semantic_words
                } else {
                    semantic_words
                };
                let observe = |owner: &RegionSetOwner, root, message: bool| {
                    owner
                        .with_owner_term_ref(root, |term| {
                            assert_eq!(term.flat_copy_words().unwrap(), expected_copy as u64);
                            let refs = if tuple {
                                let first = term.tuple_element_word(0).unwrap().unwrap();
                                let second = term.tuple_element_word(1).unwrap().unwrap();
                                assert_eq!(first == second, !message);
                                vec![first, second]
                            } else {
                                vec![root]
                            };
                            for word in refs {
                                owner
                                    .with_owner_term_ref(word, |reference| {
                                        reference
                                            .with_ordinary_ref(|reference| {
                                                assert_eq!(reference.ids(), ids.as_slice())
                                            })
                                            .unwrap()
                                            .unwrap();
                                    })
                                    .unwrap();
                            }
                            term.exact_hash().unwrap()
                        })
                        .unwrap()
                };
                let source_hash = observe(&sender, root, false);
                let mut receiver = copy_destination(&domain, 32, 0);
                let copied = receiver
                    .with_prepared_resident_message_copy(
                        &sender,
                        &domain.lease,
                        &[root],
                        RegionSetFragmentInstallVHeapBase::default(),
                        None,
                        |loan| {
                            loan.expect("local reference messages fit direct storage")
                                .commit()
                                .unwrap()
                        },
                    )
                    .unwrap();
                assert_eq!(copied.allocation_words, expected_copy);
                assert_eq!(
                    copied.constructed_words,
                    if tuple {
                        3 + 2 * direct_words
                    } else {
                        direct_words
                    }
                );
                assert_eq!(receiver.core.as_ref().unwrap().cold.len(), 0);
                assert_eq!(
                    receiver.generation_word_lens().0,
                    if tuple {
                        3 + 2 * direct_words
                    } else {
                        direct_words
                    }
                );
                let mut roots = [copied.exported_root];
                assert_eq!(observe(&receiver, roots[0], true), source_hash);
                for kind in [
                    RegionSetCollectionKind::Minor,
                    RegionSetCollectionKind::Full,
                ] {
                    receiver
                        .compact_stopped_roots(&domain.lease, kind, &mut roots)
                        .unwrap();
                    assert_eq!(observe(&receiver, roots[0], true), source_hash);
                    assert_heap_stock_matches_census(&receiver);
                }
                receiver.close();
                sender.close();
            }
        }
    }
}

#[test]
fn local_ref_fragment_import_preserves_extent_and_message_occurrences() {
    let domain = Domain::new();
    for len in 1..=5 {
        let mut ids = vec![0; len];
        ids[0] = 8;
        if len > 3 {
            ids[3] = u32::MAX;
        }
        let identity = domain.vm.mint_ref_words(&ids).unwrap();
        let physical = if len > 3 { 4 } else { 3 };
        let semantic = identity.beam_heap_words() as usize;
        let mut sender = copy_destination(&domain, 32, 0);
        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let reference = builder.reference(identity.clone())?;
            let tuple = builder.tuple(&[reference, reference])?;
            builder.select_result(tuple)
        })
        .unwrap()
        .prepare_same_vm_process_term_build_with_transient_pins(
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            0,
            0,
        )
        .unwrap();
        let built = sender
            .install_prepared_term_build(
                &domain.lease,
                Box::new([]),
                RegionSetFragmentInstallVHeapBase::default(),
                plan,
            )
            .unwrap();
        let detached = sender
            .detach_fragment_root_batch_for_test(&domain.lease, &[built.exported_root])
            .result
            .unwrap()
            .fragment
            .into_owned_roots()
            .unwrap()
            .into_terms()
            .next()
            .unwrap();
        for capacity in [0, 32] {
            for message in [false, true] {
                let mut receiver = copy_destination(&domain, capacity, 0);
                let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
                    vec![detached.clone()],
                    |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                )
                .unwrap();
                let prepared = if message {
                    prepared.with_incoming_message_allocation(None)
                } else {
                    prepared
                };
                let commit = receiver
                    .install_prepared_same_vm_owned_term_import_batch(
                        &domain.lease,
                        Box::new([]),
                        prepared,
                        RegionSetFragmentInstallVHeapBase::default(),
                    )
                    .unwrap_or_else(|error| {
                        panic!("len {len}, capacity {capacity}, message {message}: {error:?}")
                    });
                let copies = if message { 2 } else { 1 };
                assert_eq!(
                    commit.report.imported_allocation_words,
                    3 + copies * semantic
                );
                assert_eq!(receiver.generation_word_lens().0, 3 + copies * physical);
                assert_eq!(receiver.core.as_ref().unwrap().cold.len(), 0);
                let mut roots = [commit.exported_roots[0]];
                let observe = |owner: &RegionSetOwner, root| {
                    let fields = owner
                        .with_owner_term_ref(root, |term| {
                            [
                                term.tuple_element_word(0).unwrap().unwrap(),
                                term.tuple_element_word(1).unwrap().unwrap(),
                            ]
                        })
                        .unwrap();
                    assert_eq!(fields[0] == fields[1], !message);
                    for field in fields {
                        assert!(matches!(
                            field.decode().unwrap(),
                            DecodedExecutionWord::Direct(_)
                        ));
                        owner
                            .with_owner_term_ref(field, |term| {
                                term.with_ordinary_ref(|identity| {
                                    assert_eq!(identity.ids(), ids.as_slice())
                                })
                                .unwrap()
                                .unwrap();
                                assert_eq!(term.flat_copy_words().unwrap(), semantic as u64);
                            })
                            .unwrap();
                    }
                    assert_heap_stock_matches_census(owner);
                };
                observe(&receiver, roots[0]);
                if !message {
                    for kind in [
                        RegionSetCollectionKind::Minor,
                        RegionSetCollectionKind::Full,
                    ] {
                        receiver
                            .compact_stopped_roots(&domain.lease, kind, &mut roots)
                            .unwrap();
                        observe(&receiver, roots[0]);
                    }
                }
                receiver.close();
            }
        }
        sender.close();
    }
}

#[test]
fn young_cursor_owned_binary_keeps_the_prepared_allocation_and_accounting() {
    let domain = Domain::new();
    let mut young = FreshDirectInput::empty();
    young.capacity = 128;
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young,
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            descriptor_capacity: 1,
        },
    )
    .unwrap();
    let bytes = vec![0x75; 257];
    let original = bytes.as_ptr() as usize;
    let mut state = RegionSetSegmentState::default();
    let mut segment = owner.open_segment(&mut state);
    let mut cursor = segment.open_young_cursor().unwrap().unwrap();
    let binary = cursor.alloc_owned_heap_bitstring(bytes, 257 * 8).unwrap();
    let report = cursor.commit().unwrap();
    assert_eq!(report.allocation_words, 8);
    assert_eq!(report.physical_words, 9);
    assert_eq!(report.young_binary_words_added, 257 / 8);
    segment
        .with_term_ref(binary, |term| {
            term.with_binary_bytes(|bytes| {
                assert_eq!(bytes, &[0x75; 257]);
                assert_eq!(
                    bytes.as_ptr() as usize,
                    original,
                    "leased output keeps the prepared Vec allocation"
                );
            })
            .unwrap()
            .unwrap();
        })
        .unwrap();
}

#[test]
fn direct_buffer_validate_interior_range_preserves_fast_paths_and_first_error() {
    let mut buffer = physical::DirectBuffer::prepare(40, &capture_allocator()).unwrap();
    buffer
        .fill_starts(1, 39, DirectStartMetadata::heap(DirectStartShape::Interior))
        .unwrap();
    // 1-word fast path on Heap Interior (0x01), plus 16-word u64 chunk across even & odd spans.
    buffer
        .validate_interior_range(DirectSpace::Young, 1, 2)
        .unwrap();
    buffer
        .validate_interior_range(DirectSpace::Young, 2, 3)
        .unwrap();
    buffer
        .validate_interior_range(DirectSpace::Young, 1, 39)
        .unwrap();
    buffer
        .validate_interior_range(DirectSpace::Young, 2, 38)
        .unwrap();

    // Non-0x01 Interior nibble (e.g. fragment bit on an Interior shape) rejects via start().
    let corrupt_interior = DirectStartMetadata {
        shape: DirectStartShape::Interior,
        placement: HeapObjectPlacement::Fragment,
        private_map_allocation: false,
    };
    buffer.set_start(3, corrupt_interior).unwrap();
    assert!(matches!(
        buffer.validate_interior_range(DirectSpace::Young, 3, 4),
        Err(B5RelocationRejection::Source(
            B5ProjectionRejection::InvalidCanonicalDescriptor
        ))
    ));
    assert!(matches!(
        buffer.validate_interior_range(DirectSpace::Young, 1, 39),
        Err(B5RelocationRejection::Source(
            B5ProjectionRejection::InvalidCanonicalDescriptor
        ))
    ));
    buffer
        .set_start(3, DirectStartMetadata::heap(DirectStartShape::Interior))
        .unwrap();

    // 1-word rejection reports InvalidDirectStart at the exact index.
    buffer
        .set_start(4, DirectStartMetadata::heap(DirectStartShape::Boxed))
        .unwrap();
    assert!(matches!(
        buffer.validate_interior_range(DirectSpace::Young, 4, 5),
        Err(B5RelocationRejection::InvalidDirectStart {
            space: DirectSpace::Young,
            index: 4,
            observed: DirectStartShape::Boxed,
        })
    ));
    buffer
        .set_start(4, DirectStartMetadata::heap(DirectStartShape::Interior))
        .unwrap();

    // Corruption inside a >16-word chunk reports the exact first offending index.
    buffer
        .set_start(27, DirectStartMetadata::heap(DirectStartShape::Cons))
        .unwrap();
    buffer
        .set_start(28, DirectStartMetadata::heap(DirectStartShape::Boxed))
        .unwrap();
    assert!(matches!(
        buffer.validate_interior_range(DirectSpace::Young, 2, 38),
        Err(B5RelocationRejection::InvalidDirectStart {
            space: DirectSpace::Young,
            index: 27,
            observed: DirectStartShape::Cons,
        })
    ));
}

#[test]
fn young_cursor_list_spine_and_tuple_builds_preserve_odd_offsets_fragment_placement_and_rollback() {
    let domain = Domain::new();
    let list_len = 25_usize;
    let mut events_vec = vec![YoungBuildEvent::List(list_len), YoungBuildEvent::Tuple(4)];
    for i in 0..4 {
        events_vec.push(YoungBuildEvent::Small(100 + i));
    }
    for i in 1..list_len {
        events_vec.push(YoungBuildEvent::Small(i as i64));
    }
    events_vec.push(YoungBuildEvent::Small(999));

    for odd_offset in [false, true] {
        for fragment_mode in [false, true] {
            let mut owner = copy_destination(&domain, 256, 0);
            let mut roots = Vec::new();
            let mut state = RegionSetSegmentState::default();
            if odd_offset {
                // Float header + payload consumes 2 words, Tuple(2) consumes 3 words -> odd young_len (5).
                let mut segment = owner.open_segment(&mut state);
                let pad = build_young(&mut segment, |cursor| {
                    cursor.alloc_float(1.5)?;
                    cursor.alloc_tuple_from_slice(&[nil_word(), nil_word()])
                })
                .unwrap()
                .unwrap();
                roots.push(pad);
                assert_eq!(
                    segment.owner().core.as_ref().unwrap().descriptor.young_len % 2,
                    1
                );
            }
            let built = {
                let mut segment = owner.open_segment(&mut state);
                let placement = if fragment_mode {
                    HeapObjectPlacement::Fragment
                } else {
                    HeapObjectPlacement::Heap
                };
                let mut cursor = segment.open_young_cursor_in(placement).unwrap().unwrap();
                let mut stream = CursorBuildEvents(events_vec.clone().into_iter());
                let word = cursor.build_from_source(&mut stream).unwrap();
                cursor.commit().unwrap();
                word
            };
            roots.push(built);
            assert_heap_stock_matches_census(&owner);
            assert!(owner.core.as_ref().unwrap().validate_geometry().is_ok());

            for kind in [
                RegionSetCollectionKind::Minor,
                RegionSetCollectionKind::Full,
            ] {
                owner
                    .compact_stopped_roots(&domain.lease, kind, &mut roots)
                    .unwrap();
                assert_heap_stock_matches_census(&owner);
                assert!(owner.core.as_ref().unwrap().validate_geometry().is_ok());
            }

            let mut current = *roots.last().unwrap();
            let head_word = owner
                .with_owner_term_ref(current, |cell| {
                    let (h, t) = cell.cons_words().unwrap().unwrap();
                    current = t;
                    h
                })
                .unwrap();
            owner
                .with_owner_term_ref(head_word, |tuple| {
                    assert_eq!(tuple.tuple_arity().unwrap(), Some(4));
                    assert_eq!(
                        tuple.tuple_element_word(3).unwrap(),
                        Some(ExecutionWord::small(103).unwrap())
                    );
                })
                .unwrap();
            for expected in 1..list_len {
                let (h, t) = owner
                    .with_owner_term_ref(current, |cell| cell.cons_words().unwrap().unwrap())
                    .unwrap();
                assert_eq!(h, ExecutionWord::small(expected as i64).unwrap());
                current = t;
            }
            assert_eq!(current, ExecutionWord::small(999).unwrap());
            owner.close();
        }
    }

    // Verify OutOfSpace rollback on reserve_list_spine leaves owner geometry untouched.
    let mut small_owner = copy_destination(&domain, 16, 0);
    let before = owner_projection_state(&small_owner);
    let mut state = RegionSetSegmentState::default();
    let mut segment = small_owner.open_segment(&mut state);
    assert!(
        build_young(&mut segment, |cursor| {
            cursor.build_from_source(&mut CursorBuildEvents(events_vec.clone().into_iter()))
        })
        .unwrap()
        .is_none()
    );
    assert_eq!(owner_projection_state(segment.owner()), before);
    assert!(
        segment
            .owner()
            .core
            .as_ref()
            .unwrap()
            .validate_geometry()
            .is_ok()
    );
}

#[test]
fn young_cursor_persistent_flat_immediate_tuple_fast_path() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let proof = execution_word_proof();

    // 1. Flat immediate tuple: {42, atom, nil, {}}
    let atom_idx = atom_registry::intern_atom(&Atom::known("flat_fast_path_test_atom"));
    let words = vec![
        proof.fragment_header(ObjectKind::Tuple, 4).unwrap(),
        proof.fragment_small(42).unwrap(),
        proof.fragment_atom(atom_idx.index()).unwrap(),
        proof.fragment_nil(),
        proof.fragment_empty_tuple(),
    ];
    let (flat_tuple_root, _weak) = fragments.fragment_tuple_from_words(
        words,
        vec![(WordOffset::new(0).unwrap(), FragmentObjectShape::Tuple)],
    );

    let mut owner = copy_destination(&domain, 128, 0);
    let mut state = RegionSetSegmentState::default();
    let copied = {
        let mut segment = owner.open_segment(&mut state);
        build_young(&mut segment, |cursor| {
            cursor.copy_persistent_root(&flat_tuple_root)
        })
        .unwrap()
        .unwrap()
    };
    owner
        .with_owner_term_ref(copied, |term| {
            assert_eq!(term.tuple_arity().unwrap(), Some(4));
            assert_eq!(
                term.tuple_element_word(0).unwrap(),
                Some(ExecutionWord::small(42).unwrap())
            );
            assert_eq!(
                term.tuple_element_word(1).unwrap(),
                Some(ExecutionWord::atom(atom_idx.index()).unwrap())
            );
            assert_eq!(
                term.tuple_element_word(2).unwrap(),
                Some(ExecutionWord::nil())
            );
            assert_eq!(
                term.tuple_element_word(3).unwrap(),
                Some(ExecutionWord::empty_tuple())
            );
        })
        .unwrap();

    // Also test copy_owned_term on the flat tuple
    let owned = flat_tuple_root
        .clone()
        .into_persistent_term_owned()
        .unwrap();
    let copied_owned = {
        let mut segment = owner.open_segment(&mut state);
        build_young(&mut segment, |cursor| cursor.copy_owned_term(&owned))
            .unwrap()
            .unwrap()
    };
    owner
        .with_owner_term_ref(copied_owned, |term| {
            assert_eq!(term.tuple_arity().unwrap(), Some(4));
            assert_eq!(
                term.tuple_element_word(0).unwrap(),
                Some(ExecutionWord::small(42).unwrap())
            );
        })
        .unwrap();

    // 2. Fragment empty tuple: {}
    let empty_words = vec![proof.fragment_header(ObjectKind::Tuple, 0).unwrap()];
    let (empty_tuple_root, _weak) = fragments.fragment_tuple_from_words(
        empty_words,
        vec![(WordOffset::new(0).unwrap(), FragmentObjectShape::Tuple)],
    );
    let copied_empty = {
        let mut segment = owner.open_segment(&mut state);
        build_young(&mut segment, |cursor| {
            cursor.copy_persistent_root(&empty_tuple_root)
        })
        .unwrap()
        .unwrap()
    };
    assert_eq!(copied_empty, ExecutionWord::empty_tuple());

    let empty_owned = empty_tuple_root.into_persistent_term_owned().unwrap();
    let copied_empty_owned = {
        let mut segment = owner.open_segment(&mut state);
        build_young(&mut segment, |cursor| cursor.copy_owned_term(&empty_owned))
            .unwrap()
            .unwrap()
    };
    assert_eq!(copied_empty_owned, ExecutionWord::empty_tuple());

    // 3. Nested tuple (fallback to copy_cursor_value): {100, {200}}
    let segment_id = SegmentId::new(1).unwrap();
    let nested_words = vec![
        proof.fragment_header(ObjectKind::Tuple, 2).unwrap(),
        proof.fragment_small(100).unwrap(),
        proof.fragment_local(
            FragmentReferenceKind::Boxed,
            segment_id,
            WordOffset::new(3).unwrap(),
        ),
        proof.fragment_header(ObjectKind::Tuple, 1).unwrap(),
        proof.fragment_small(200).unwrap(),
    ];
    let (nested_root, _weak) = fragments.fragment_tuple_from_words(
        nested_words,
        vec![
            (WordOffset::new(0).unwrap(), FragmentObjectShape::Tuple),
            (WordOffset::new(3).unwrap(), FragmentObjectShape::Tuple),
        ],
    );
    let copied_nested = {
        let mut segment = owner.open_segment(&mut state);
        build_young(&mut segment, |cursor| {
            cursor.copy_persistent_root(&nested_root)
        })
        .unwrap()
        .unwrap()
    };
    owner
        .with_owner_term_ref(copied_nested, |outer| {
            assert_eq!(outer.tuple_arity().unwrap(), Some(2));
            assert_eq!(
                outer.tuple_element_word(0).unwrap(),
                Some(ExecutionWord::small(100).unwrap())
            );
            let inner_word = outer.tuple_element_word(1).unwrap().unwrap();
            owner
                .with_owner_term_ref(inner_word, |inner| {
                    assert_eq!(inner.tuple_arity().unwrap(), Some(1));
                    assert_eq!(
                        inner.tuple_element_word(0).unwrap(),
                        Some(ExecutionWord::small(200).unwrap())
                    );
                })
                .unwrap();
        })
        .unwrap();

    // 4. Cross-VM rejection
    let foreign_domain = Domain::new();
    let foreign_fragments = HamtFragmentDomain::new(&foreign_domain.vm);
    let (foreign_root, _weak) = foreign_fragments.tuple_root(&[1, 2, 3]);
    let foreign_owned = foreign_root.clone().into_persistent_term_owned().unwrap();

    let mut segment = owner.open_segment(&mut state);
    assert!(matches!(
        build_young(&mut segment, |cursor| cursor
            .copy_persistent_root(&foreign_root)),
        Err(RegionSetTermBuildRejection::InvalidBuiltTerm)
    ));
    assert!(matches!(
        build_young(&mut segment, |cursor| cursor
            .copy_owned_term(&foreign_owned)),
        Err(RegionSetTermBuildRejection::InvalidBuiltTerm)
    ));

    owner.close();
}

#[test]
fn young_cursor_alloc_byte_list_and_drain_prefix_roundtrip() {
    let domain = Domain::new();
    let mut owner = copy_destination(&domain, 25_000, 0);
    let mut state = RegionSetSegmentState::default();
    let mut segment = owner.open_segment(&mut state);

    let payload: Vec<u8> = (0..10_000).map(|i| (i % 256) as u8).collect();
    let (mut list_slot, mut out_of_range_slot, mut improper_slot, empty_slot) =
        build_young(&mut segment, |cursor| {
            let proper = cursor.alloc_byte_list(&payload, nil_word())?;
            let tail_256 = cursor.alloc_cons(ExecutionWord::small(256).unwrap(), nil_word())?;
            let out_of_range = cursor.alloc_byte_list(b"AB", tail_256)?;
            let improper = cursor.alloc_byte_list(b"XY", ExecutionWord::small(99).unwrap())?;
            let empty = cursor.alloc_byte_list(&[], nil_word())?;
            Ok((proper, out_of_range, improper, empty))
        })
        .unwrap()
        .unwrap();

    assert_eq!(empty_slot, nil_word());

    let mut drained = Vec::new();
    let mut buf = [0_u8; 512];
    loop {
        let count = segment
            .drain_byte_list_prefix_into(&mut list_slot, &mut buf)
            .unwrap();
        if count == 0 {
            break;
        }
        drained.extend_from_slice(&buf[..count]);
    }
    assert_eq!(drained, payload);
    assert_eq!(list_slot, nil_word());

    let mut small_buf = [0_u8; 16];
    assert_eq!(
        segment
            .drain_byte_list_prefix_into(&mut out_of_range_slot, &mut small_buf)
            .unwrap(),
        2
    );
    assert_eq!(&small_buf[..2], b"AB");
    assert_eq!(
        segment
            .drain_byte_list_prefix_into(&mut out_of_range_slot, &mut small_buf)
            .unwrap(),
        0
    );
    let mut head_slot = nil_word();
    assert!(matches!(
        segment.project_list_cell_into(&mut out_of_range_slot, &mut head_slot),
        Ok(RegionSetResidentListCell::Cons)
    ));
    assert_eq!(head_slot, ExecutionWord::small(256).unwrap());

    assert_eq!(
        segment
            .drain_byte_list_prefix_into(&mut improper_slot, &mut small_buf)
            .unwrap(),
        2
    );
    assert_eq!(&small_buf[..2], b"XY");
    assert_eq!(
        segment
            .drain_byte_list_prefix_into(&mut improper_slot, &mut small_buf)
            .unwrap(),
        0
    );
    assert_eq!(improper_slot, ExecutionWord::small(99).unwrap());

    owner.close();
}

#[test]
fn segment_exact_equality_compares_bigints_and_binary_windows_in_nested_slices() {
    let domain = Domain::new();
    let mut young = FreshDirectInput::empty();
    let short_views = [8, 9].map(|offset| {
        append_direct_object(
            &mut young,
            leased_binary_words(
                ObjectKind::Binary,
                offset * 8,
                32 * 8,
                1,
                DescriptorSlotGeneration::INITIAL,
            ),
        )
    });
    young.capacity = 512;
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young,
            old: FreshDirectInput::empty(),
            // Copied iovec backing keeps small subwindows leased; ordinary
            // alloc_sub_binary normalizes them to inline HeapBinary storage.
            resident_descriptors: Box::new([Some(ResidentDescriptorInput::BinaryLease(
                ResidentBinaryLeaseDescriptor::from_validated_owner(
                    BinaryLeaseGeneration::Young,
                    BinaryOwnerLease::try_from_iovec_copied_bytes((32_u8..160).collect()).unwrap(),
                ),
            ))]),
            descriptor_capacity: 8,
        },
    )
    .unwrap();
    let [short_sub, short_unequal] = short_views.map(|index| {
        owner
            .direct_execution_word_for_test(DirectSpace::Young, index, DirectKind::Boxed)
            .unwrap()
    });
    let mut state = RegionSetSegmentState::default();
    let mut segment = owner.open_segment(&mut state);
    let pairs = build_young(&mut segment, |cursor| {
        let mut pairs = Vec::new();
        let a = cursor.alloc_bigint_limbs(ResidentBigIntSign::Positive, &[7, 9])?;
        let b = cursor.alloc_bigint_limbs(ResidentBigIntSign::Positive, &[7, 9])?;
        let c = cursor.alloc_bigint_limbs(ResidentBigIntSign::Negative, &[7, 9])?;
        let d = cursor.alloc_bigint_limbs(ResidentBigIntSign::Positive, &[8, 9])?;
        pairs.extend([(a, b, true), (a, c, false), (a, d, false)]);
        let bytes: Vec<u8> = (0..192).map(|i| i as u8).collect();
        let backing = cursor.alloc_owned_heap_bitstring(bytes.clone(), 192 * 8)?;
        let leased = cursor.alloc_owned_heap_bitstring(bytes[32..160].to_vec(), 128 * 8)?;
        let sub = cursor.alloc_sub_binary(backing, 32, 128)?;
        let unequal = cursor.alloc_sub_binary(backing, 31, 128)?;
        pairs.extend([(leased, sub, true), (leased, unequal, false)]);
        let inline = cursor.alloc_heap_binary(&bytes[40..72])?;
        pairs.extend([(inline, short_sub, true), (inline, short_unequal, false)]);
        let leaves = pairs.clone();
        for (left, right, equal) in leaves {
            let a = cursor.alloc_tuple_from_slice(&[left, nil_word()])?;
            let b = cursor.alloc_tuple_from_slice(&[right, nil_word()])?;
            pairs.push((a, b, equal));
            // Two compound siblings enter the branching-slice continuation.
            let a = cursor.alloc_tuple_from_slice(&[a, a])?;
            let b = cursor.alloc_tuple_from_slice(&[b, b])?;
            pairs.push((a, b, equal));
        }
        Ok(pairs)
    })
    .unwrap()
    .unwrap();
    for (left, right, equal) in pairs {
        assert_ne!(left, right);
        assert_eq!(segment.exact_equal_words(left, right), Ok(Ok(equal)));
        assert_eq!(segment.exact_equal_words(right, left), Ok(Ok(equal)));
    }
}

#[test]
fn large_bigint_minor_slice_copy_preserves_limbs_and_word_faults() {
    let domain = Domain::new();
    let limbs = (1..=11_500).collect::<Vec<u64>>();
    // A full prefix uses the growing draft; spare space uses retained Young.
    for capacity in [limbs.len() + 2, 12_000] {
        let mut young = FreshDirectInput::empty();
        let start = append_direct_object(
            &mut young,
            direct_bigint_words(ResidentBigIntSign::Negative, &limbs),
        );
        young.capacity = capacity;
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
        let mut roots = [owner
            .direct_execution_word_for_test(DirectSpace::Young, start, DirectKind::Boxed)
            .unwrap()];
        // First retain the Fresh payload in Young, then copy its survivor to Old.
        for promoted in [false, true] {
            let before = owner_projection_state(&owner);
            for index in [1, 2, 5751, 11_502] {
                let fault = if promoted {
                    RelocationFaultPoint::AfterOldWord(index)
                } else {
                    RelocationFaultPoint::AfterYoungWord(index)
                };
                let result = owner.prepare_stopped_collection_with_admission(
                    Some(&domain.lease),
                    &roots,
                    B5CollectionMode::Minor,
                    None,
                    &RelocationFaultSelector::selected(fault),
                    |_| true,
                    |_| capacity,
                );
                assert!(
                    matches!(result, Err(B5RelocationRejection::Injected(observed)) if observed == fault)
                );
                assert_eq!(owner_projection_state(&owner), before);
            }
            owner
                .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Minor, &mut roots)
                .unwrap();
            owner
                .with_owner_term_ref(roots[0], |term| {
                    let mut copied = vec![0; limbs.len()];
                    assert_eq!(
                        term.copy_integer_limb_window(0, &mut copied).unwrap(),
                        Some(limbs.len())
                    );
                    assert_eq!(copied, limbs);
                    assert_eq!(
                        term.integer_sign_magnitude().unwrap(),
                        RegionSetIntegerSignMagnitude::NegativeOverflow
                    );
                })
                .unwrap();
        }
        owner
            .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Full, &mut roots)
            .unwrap();
        owner
            .with_owner_term_ref(roots[0], |term| {
                let mut copied = vec![0; limbs.len()];
                assert_eq!(
                    term.copy_integer_limb_window(0, &mut copied).unwrap(),
                    Some(limbs.len())
                );
                assert_eq!(copied, limbs);
            })
            .unwrap();
    }
}

#[test]
fn young_cursor_list_cohorts_keep_order_and_refused_tuple_groups_roll_back() {
    let domain = Domain::new();
    let fields: Vec<_> = (1..=4).map(|n| ExecutionWord::small(n).unwrap()).collect();
    let mut owner = copy_destination(&domain, 64, 0);
    let mut state = RegionSetSegmentState::default();
    let (root, report) = owner
        .open_segment(&mut state)
        .with_young_cursor(|cursor| {
            let tuples = cursor.alloc_tuple_list_from_fields(2, &fields)?;
            let list = cursor.alloc_list_from_slice(&fields)?;
            cursor.alloc_tuple_from_slice(&[tuples, list])
        })
        .unwrap()
        .unwrap();
    assert_eq!(report.allocation_words, 21);
    owner
        .with_owner_term_ref(root, |root| {
            root.with_tuple_element(0, |tuples| {
                let mut seen = Vec::new();
                tuples
                    .visit_list(8, |item| {
                        let RegionSetListItem::Element(tuple) = item else {
                            panic!("proper tuple list")
                        };
                        let left = tuple
                            .with_tuple_element(0, |value| value.as_small().unwrap())
                            .unwrap()
                            .unwrap();
                        let right = tuple
                            .with_tuple_element(1, |value| value.as_small().unwrap())
                            .unwrap()
                            .unwrap();
                        seen.push((left, right));
                        true
                    })
                    .unwrap();
                assert_eq!(seen, [(1, 2), (3, 4)]);
            })
            .unwrap()
            .unwrap();
            root.with_tuple_element(1, |list| {
                let mut seen = Vec::new();
                list.visit_list(8, |item| {
                    let RegionSetListItem::Element(value) = item else {
                        panic!("proper scalar list")
                    };
                    seen.push(value.as_small().unwrap());
                    true
                })
                .unwrap();
                assert_eq!(seen, [1, 2, 3, 4]);
            })
            .unwrap()
            .unwrap();
        })
        .unwrap();
    let mut roots = [root];
    owner
        .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Full, &mut roots)
        .unwrap();
    assert_eq!(owner.heap_word_observation().young_words, 21);
    owner.close();

    let mut owner = copy_destination(&domain, 16, 0);
    let before = owner_projection_state(&owner);
    let mut state = RegionSetSegmentState::default();
    let mut segment = owner.open_segment(&mut state);
    let mut cursor = segment.open_young_cursor().unwrap().unwrap();
    assert!(cursor.alloc_tuple_list_from_fields(0, &fields).is_err());
    assert!(cursor.alloc_tuple_list_from_fields(3, &fields).is_err());
    assert!(
        cursor
            .alloc_tuple_list_from_fields(1, &[fields[0]; 5])
            .is_err()
    );
    assert!(
        cursor.commit().is_err(),
        "caught partial cohort cannot publish"
    );
    assert_eq!(owner_projection_state(segment.owner()), before);
}

#[test]
fn young_cursor_tuple_list_extents_keep_odd_starts_and_both_placements() {
    let domain = Domain::new();
    for placement in [HeapObjectPlacement::Heap, HeapObjectPlacement::Fragment] {
        for arity in [1_usize, 2, 3, 8] {
            for count in [0_usize, 1, 3, 16] {
                let expected: Vec<_> = (1..=count * arity)
                    .map(|value| i64::try_from(value).unwrap())
                    .collect();
                let fields: Vec<_> = expected
                    .iter()
                    .map(|&value| ExecutionWord::small(value).unwrap())
                    .collect();
                let mut owner = copy_destination(&domain, 256, 0);
                let mut state = RegionSetSegmentState::default();
                let (mut roots, report) = {
                    let mut segment = owner.open_segment(&mut state);
                    let mut cursor = segment.open_young_cursor_in(placement).unwrap().unwrap();
                    let prefix = cursor
                        .alloc_tuple_from_slice(&[ExecutionWord::nil(); 2])
                        .unwrap();
                    let root = cursor.alloc_tuple_list_from_fields(arity, &fields).unwrap();
                    ([prefix, root], cursor.commit().unwrap())
                };
                let words = 3 + count * (arity + 3);
                assert_eq!(report.allocation_words, words);
                assert_eq!(report.physical_words, words);
                let verify = |owner: &RegionSetOwner, root| {
                    owner
                        .with_owner_term_ref(root, |list| {
                            let mut actual = Vec::new();
                            list.visit_list(count + 1, |item| {
                                let RegionSetListItem::Element(tuple) = item else {
                                    panic!("proper tuple list")
                                };
                                for index in 0..arity {
                                    actual.push(
                                        tuple
                                            .with_tuple_element(index, |field| {
                                                field.as_small().unwrap()
                                            })
                                            .unwrap()
                                            .unwrap(),
                                    );
                                }
                                true
                            })
                            .unwrap();
                            assert_eq!(actual, expected);
                        })
                        .unwrap();
                };
                verify(&owner, roots[1]);
                for kind in [
                    RegionSetCollectionKind::Minor,
                    RegionSetCollectionKind::Full,
                ] {
                    owner
                        .compact_stopped_roots(&domain.lease, kind, &mut roots)
                        .unwrap();
                    verify(&owner, roots[1]);
                    let stock = owner.heap_word_observation();
                    assert_eq!(stock.young_words + stock.old_words, words);
                }
                owner.close();
            }
        }
    }
}

#[test]
fn young_cursor_inline_binary_cohorts_preserve_bytes_stock_and_collection() {
    let domain = Domain::new();
    let bytes: Vec<Vec<u8>> = [0, 1, 7, 8, 9, 31, 32, 63, 64]
        .into_iter()
        .enumerate()
        .map(|(index, len)| {
            (0..len)
                .map(|offset| u8::try_from((index + offset * 29) % 256).unwrap())
                .collect()
        })
        .collect();
    for placement in [HeapObjectPlacement::Heap, HeapObjectPlacement::Fragment] {
        let mut owner = copy_destination(&domain, 256, 0);
        let mut state = RegionSetSegmentState::default();
        let (mut roots, report) = {
            let mut segment = owner.open_segment(&mut state);
            let mut cursor = segment.open_young_cursor_in(placement).unwrap().unwrap();
            let prefix = cursor
                .alloc_tuple_from_slice(&[ExecutionWord::nil(); 2])
                .unwrap();
            let mut binaries = Vec::new();
            cursor
                .alloc_inline_binaries_into(0, 0, core::iter::empty(), &mut binaries)
                .unwrap();
            assert!(binaries.is_empty());
            cursor
                .alloc_inline_binaries_into(
                    bytes.len(),
                    bytes.iter().map(|value| 3 + value.len().div_ceil(8)).sum(),
                    bytes.iter().map(Vec::as_slice),
                    &mut binaries,
                )
                .unwrap();
            let root = cursor.alloc_tuple_from_slice(&binaries).unwrap();
            ([prefix, root], cursor.commit().unwrap())
        };
        let semantic = 4
            + bytes.len()
            + bytes
                .iter()
                .map(|value| 2 + value.len().div_ceil(8))
                .sum::<usize>();
        assert_eq!(report.allocation_words, semantic);
        assert_eq!(report.physical_words, semantic + bytes.len());
        assert_eq!(report.young_binary_words_added, 0);
        let verify = |owner: &RegionSetOwner, root| {
            owner
                .with_owner_term_ref(root, |tuple| {
                    for (index, expected) in bytes.iter().enumerate() {
                        tuple
                            .with_tuple_element(index, |binary| {
                                binary
                                    .with_binary_bytes(|actual| {
                                        assert_eq!(actual, expected.as_slice());
                                    })
                                    .unwrap()
                                    .unwrap();
                            })
                            .unwrap()
                            .unwrap();
                    }
                })
                .unwrap();
        };
        verify(&owner, roots[1]);
        for kind in [
            RegionSetCollectionKind::Minor,
            RegionSetCollectionKind::Full,
        ] {
            owner
                .compact_stopped_roots(&domain.lease, kind, &mut roots)
                .unwrap();
            verify(&owner, roots[1]);
            let stock = owner.heap_word_observation();
            assert_eq!(stock.young_words + stock.old_words, semantic);
        }
        owner.close();
    }
}

#[test]
fn young_cursor_inline_binary_cohort_refusal_and_plan_mismatch_leave_no_publication() {
    let domain = Domain::new();
    let bytes = [7_u8; 64];
    let oversized = [0_u8; 65];
    let small = &bytes[..1];
    let mut owner = copy_destination(&domain, 16, 0);
    let before = owner_projection_state(&owner);
    let mut state = RegionSetSegmentState::default();
    for (count, physical, inputs) in [
        (1, 12, vec![oversized.as_slice()]),
        (2, 22, vec![bytes.as_slice(); 2]),
        (2, 8, vec![small]),
        (1, 4, vec![small, small]),
        (1, 4, vec![&bytes[..9]]),
        (1, 5, vec![small]),
    ] {
        let mut segment = owner.open_segment(&mut state);
        let mut cursor = segment.open_young_cursor().unwrap().unwrap();
        cursor
            .alloc_tuple_from_slice(&[ExecutionWord::nil(); 2])
            .unwrap();
        let mut output = vec![ExecutionWord::nil()];
        assert!(
            cursor
                .alloc_inline_binaries_into(count, physical, inputs.into_iter(), &mut output)
                .is_err()
        );
        assert_eq!(output, [ExecutionWord::nil()]);
        assert!(cursor.commit().is_err());
        assert_eq!(owner_projection_state(segment.owner()), before);
    }
    owner.close();
}

#[test]
fn young_cursor_resource_magic_references_reuse_identity_and_keep_custody() {
    let domain = Domain::new();
    let (resource, _, _) = resource_fixture(None);
    let mut owner = copy_destination(&domain, 32, 2);
    let mut state = RegionSetSegmentState::default();
    let (root, report) = owner
        .open_segment(&mut state)
        .with_young_cursor(|cursor| {
            let first = cursor.alloc_resource_magic_reference(&resource)?;
            let second = cursor.alloc_resource_magic_reference(&resource)?;
            cursor.alloc_tuple_from_slice(&[first, second])
        })
        .unwrap()
        .unwrap();
    assert_eq!(report.allocation_words, 9);
    assert_eq!(report.young_binary_words_added, 0);
    let mut roots = [root];
    for collection in [
        RegionSetCollectionKind::Minor,
        RegionSetCollectionKind::Full,
    ] {
        owner
            .compact_stopped_roots(&domain.lease, collection, &mut roots)
            .unwrap();
        owner
            .with_owner_term_ref(roots[0], |root| {
                root.with_tuple(|tuple| {
                    tuple
                        .with_element(0, |first| {
                            tuple
                                .with_element(1, |second| {
                                    assert!(first.exact_equal(&second).unwrap());
                                    for reference in [first, second] {
                                        assert_eq!(
                                            reference.class().unwrap(),
                                            LexicalTermClass::Reference
                                        );
                                        assert!(resource.ptr_eq(
                                            &reference.as_resource_ref().unwrap().unwrap()
                                        ));
                                    }
                                })
                                .unwrap();
                        })
                        .unwrap();
                })
                .unwrap()
                .unwrap();
            })
            .unwrap();
    }
    owner.close();

    let mut owner = copy_destination(&domain, 32, 0);
    let before = owner_projection_state(&owner);
    let mut state = RegionSetSegmentState::default();
    {
        let mut segment = owner.open_segment(&mut state);
        let mut cursor = segment.open_young_cursor().unwrap().unwrap();
        assert!(matches!(
            cursor.alloc_resource_magic_reference(&resource),
            Err(YoungAllocError::OutOfSpace { .. })
        ));
    }
    assert_eq!(owner_projection_state(&owner), before);
    owner.close();
}
