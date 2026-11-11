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
            resident_descriptors: Box::new([Some(float(1.0)), Some(float(2.0))]),
            descriptor_capacity: 3,
        },
    )
    .unwrap()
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
        let reused = cursor.alloc_float(3.0).unwrap();
        let appended = cursor.alloc_float(4.0).unwrap();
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
        cursor.alloc_float(1.0).unwrap();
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
    let first = build_young(&mut segment, |cursor| cursor.alloc_float(1.25))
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
    let second = build_young(&mut segment, |cursor| cursor.alloc_float(2.5))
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
    let third = build_young(&mut segment, |cursor| cursor.alloc_float(3.75))
        .unwrap()
        .unwrap();
    segment.with_term_ref(roots[0], |term| assert!(matches!(term.as_number().unwrap(), Some(RegionSetNumber::Float(value)) if value == 1.25))).unwrap();
    segment.with_term_ref(third, |term| assert!(matches!(term.as_number().unwrap(), Some(RegionSetNumber::Float(value)) if value == 3.75))).unwrap();
    let (DecodedExecutionWord::External(old), DecodedExecutionWord::External(new)) =
        (second.decode().unwrap(), third.decode().unwrap())
    else {
        panic!("float shells use cold seats");
    };
    assert_eq!(old.owner_slot(), new.owner_slot());
    assert_ne!(
        segment.owner().core.as_ref().unwrap().cold[1].generation,
        retired_generation
    );
    // Inert words carry no generation or retained-root authority. The typed
    // seat generation advances when the discarded value is actually reclaimed.
}

struct CursorBuildEvents(std::vec::IntoIter<YoungBuildEvent<'static>>);
impl YoungBuildSource for CursorBuildEvents {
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
    for (event, expected) in [
        (
            YoungBuildEvent::Pid(foreign.vm.mint_pid(1, 2).unwrap()),
            RegionSetTermBuildRejection::PidIdentity,
        ),
        (
            YoungBuildEvent::Port(foreign.vm.mint_port(3).unwrap()),
            RegionSetTermBuildRejection::PortIdentity,
        ),
        (
            YoungBuildEvent::Reference(foreign.vm.mint_ref([1, 2, 3]).unwrap()),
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
                event,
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

fn decoded_small_map_events(pairs: usize) -> CursorBuildEvents {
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

#[test]
fn young_cursor_decoded_records_preserve_declaration_order_and_physical_stock() {
    for fields in [0, 1, 3, 65] {
        let domain = Domain::new();
        let mut owner = copy_destination(&domain, 8192, 1);
        let module = crate::atom_registry::intern("cursor_native_module");
        let name = crate::atom_registry::intern("cursor_native_record");
        let mut names: Vec<_> = (0..fields)
            .map(|index| {
                crate::atom_registry::intern(&format!("cursor_native_{fields}_field_{index}"))
            })
            .collect();
        if fields > 1 {
            names.rotate_left(1);
        }
        let mut events = vec![
            YoungBuildEvent::NativeRecord(fields),
            YoungBuildEvent::NativeRecordDefinition(fields),
            YoungBuildEvent::Atom(module.clone()),
            YoungBuildEvent::Atom(name.clone()),
            YoungBuildEvent::Atom(crate::atom_registry::intern("true")),
        ];
        events.extend(names.iter().cloned().map(YoungBuildEvent::Atom));
        events.extend((0..fields).map(|index| YoungBuildEvent::Small(index as i64)));
        let mut state = RegionSetSegmentState::default();
        let mut segment = owner.open_segment(&mut state);
        let word = build_young(&mut segment, |cursor| {
            let word = cursor.build_from_source(&mut CursorBuildEvents(events.into_iter()))?;
            let expected = if fields == 0 { 8 } else { fields * 3 + 9 };
            assert_eq!(cursor.allocation_report().physical_words, expected);
            assert_eq!(cursor.allocation_report().allocation_words, expected);
            Ok(word)
        })
        .unwrap()
        .unwrap();
        let mut roots = [word];
        for kind in [
            None,
            Some(RegionSetCollectionKind::Minor),
            Some(RegionSetCollectionKind::Full),
        ] {
            if let Some(kind) = kind {
                segment
                    .owner_mut()
                    .compact_stopped_roots(&domain.lease, kind, &mut roots)
                    .unwrap();
            }
            segment
                .with_term_ref(roots[0], |term| {
                    term.with_native_record(|record| {
                        assert_eq!(record.module(), module.atom());
                        assert_eq!(record.name(), name.atom());
                        assert!(record.is_exported());
                        assert_eq!(record.field_count(), fields);
                        for (index, name) in names.iter().enumerate() {
                            assert_eq!(record.field_name(index), Some(name.atom()));
                        }
                    })
                    .unwrap()
                    .unwrap();
                    for index in 0..fields {
                        assert_eq!(
                            term.with_native_record_field_at(index, |value| value.as_small())
                                .unwrap(),
                            Some(Some(index as i64))
                        );
                    }
                })
                .unwrap();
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
