//! Local published-source regression laws.

use super::*;

const ACTIVE_WRITER_CAPACITY: usize = 128;
const ACTIVE_WRITER_BITS: u64 = 101;

fn bounded_map_fixture(
    domain: &Domain,
    unrelated_cold_slots: usize,
) -> (RegionSetOwner, ExecutionWord) {
    // Keep a small address-like tuple in the immutable Store, and add a
    // resident overlay value that points to a nested FlatMap. The latter
    // exercises borrowed-source compound projection without
    // adding a fixture-only resident tuple constructor.
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let (address_tuple, _tuple_backing_probe) = fragments.tuple_root(&[6, 60]);
    let mut base_pairs = (0..3)
        .map(|key| (persistent_small(key), persistent_small(key * 10 + 1)))
        .collect::<Vec<_>>();
    base_pairs.push((persistent_small(4), address_tuple));
    let store = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(domain.vm.clone(), base_pairs).unwrap(),
    );
    let origin_slot = unrelated_cold_slots;
    let nested_map_slot = origin_slot + 1;
    let hamt_slot = nested_map_slot + 1;
    let root_slot = u32::try_from(hamt_slot + 1).unwrap();
    let one_based_origin_slot = u32::try_from(origin_slot + 1).unwrap();
    let nested_map_one_based_slot = u32::try_from(nested_map_slot + 1).unwrap();
    let overlay_hash = store
        .map_update_hash_for_test(&persistent_small(3))
        .unwrap();
    let mut resident_descriptors = (0..unrelated_cold_slots)
        .map(|index| Some(float(index as f64)))
        .collect::<Vec<_>>();
    resident_descriptors.push(Some(ResidentDescriptorInput::MapOrigin(
        ResidentMapOriginDescriptor::new([
            ExecutionWord::small(3).unwrap(),
            external_word(nested_map_one_based_slot),
        ]),
    )));
    resident_descriptors.push(Some(ResidentDescriptorInput::FlatMap(
        ResidentFlatMapDescriptor::new(
            1,
            FlatMapPhysicalOrder::CanonicalAtBuild,
            vec![
                ExecutionWord::small(6).unwrap(),
                ExecutionWord::small(60).unwrap(),
            ]
            .into_boxed_slice(),
        )
        .unwrap(),
    )));
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: resident_descriptors.into_boxed_slice(),
            hamt_descriptors: vec![hybrid_hamt_descriptor_for_store_origin_hash(
                store,
                hamt_slot,
                one_based_origin_slot,
                overlay_hash,
            )]
            .into_boxed_slice(),
            descriptor_capacity: unrelated_cold_slots + 3,
        },
    )
    .unwrap();
    (owner, external_word(root_slot))
}

fn active_writers_fixture(
    domain: &Domain,
    writer_count: usize,
    unrelated_cold_slots: usize,
) -> (RegionSetOwner, Box<[ExecutionWord]>) {
    assert!(writer_count > 0);
    let byte_len = usize::try_from(ACTIVE_WRITER_BITS.div_ceil(8)).unwrap();
    let payload = vec![0xa5; byte_len];
    let mut young = FreshDirectInput::empty();
    let mut roots = Vec::with_capacity(writer_count);
    let mut descriptors = Vec::with_capacity(writer_count + unrelated_cold_slots);

    for index in 0..writer_count {
        let mut descriptor =
            ResidentBinaryLeaseDescriptor::try_active_writable(ACTIVE_WRITER_CAPACITY).unwrap();
        descriptor
            .owner
            .append_active_writable(&payload, ACTIVE_WRITER_BITS, None)
            .unwrap();
        let kind = if ACTIVE_WRITER_BITS.is_multiple_of(8) {
            ObjectKind::Binary
        } else {
            ObjectKind::BitBinary
        };
        let direct_index = append_direct_object(
            &mut young,
            active_writable_binary_words(
                kind,
                0,
                ACTIVE_WRITER_BITS,
                descriptor.writable_epoch,
                u32::try_from(index + 1).unwrap(),
                DescriptorSlotGeneration::INITIAL,
            ),
        );
        roots.push(direct_index);
        descriptors.push(Some(ResidentDescriptorInput::BinaryLease(descriptor)));
    }
    descriptors.extend((0..unrelated_cold_slots).map(|index| Some(float(index as f64))));

    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young,
            old: FreshDirectInput::empty(),
            resident_descriptors: descriptors.into_boxed_slice(),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: writer_count + unrelated_cold_slots,
        },
    )
    .unwrap();
    let source = LiveB5Source::open(&owner).unwrap();
    let roots = roots
        .into_iter()
        .map(|index| {
            assert_eq!(
                source.start(DirectSpace::Young, index).unwrap(),
                DirectStartShape::Boxed
            );
            let pointer = source
                .core
                .direct(DirectSpace::Young)
                .pointer(index)
                .unwrap();
            ExecutionWord::direct(pointer, DirectKind::Boxed).unwrap()
        })
        .collect::<Vec<_>>()
        .into_boxed_slice();
    (owner, roots)
}

fn standalone_term<'owner>(
    owner: &'owner RegionSetOwner,
    word: ExecutionWord,
) -> RegionSetTermRef<'owner> {
    RegionSetTermRef {
        owner,
        source: None,
        word,
        _thread_bound: PhantomData,
    }
}

fn assert_fixture_map_projection(projection: RegionSetBoundedMapProjection) {
    let RegionSetBoundedMapProjection::Pairs(mut pairs) = projection else {
        panic!("the fixture map projects to bounded pairs")
    };
    pairs.sort_by_key(|(key, _)| match key {
        LexicalBoundedMapField::Small(value) => *value,
        _ => panic!("the fixture map uses small integer keys"),
    });
    assert_eq!(pairs.len(), 5);
    assert_eq!(
        pairs[0],
        (
            LexicalBoundedMapField::Small(0),
            LexicalBoundedMapField::Small(1)
        )
    );
    assert_eq!(
        pairs[1],
        (
            LexicalBoundedMapField::Small(1),
            LexicalBoundedMapField::Small(11)
        )
    );
    assert_eq!(
        pairs[2],
        (
            LexicalBoundedMapField::Small(2),
            LexicalBoundedMapField::Small(21)
        )
    );
    assert_eq!(
        pairs[3],
        (
            LexicalBoundedMapField::Small(3),
            LexicalBoundedMapField::Other
        )
    );
    assert_eq!(
        pairs[4],
        (
            LexicalBoundedMapField::Small(4),
            LexicalBoundedMapField::SmallTuple(vec![6, 60].into_boxed_slice())
        )
    );
}

#[test]
fn local_and_standalone_map_projection_refuse_malformed_cold_geometry() {
    let domain = Domain::new();
    let (mut owner, map) = bounded_map_fixture(&domain, 1);
    let original_length = owner.corrupt_cold_length_for_test(0).unwrap();
    assert!(matches!(
        LiveB5Source::open(&owner),
        Err(B5RelocationRejection::Source(
            B5ProjectionRejection::AllocationExtentMismatch
        ))
    ));

    let local = owner.with_owner_term_read_loan(|loan| {
        loan.with_term_ref(map, |term| term.bounded_map_pairs(5, 2))
    });

    let standalone = standalone_term(&owner, map).bounded_map_pairs(5, 2);
    owner
        .restore_cold_length_for_test(0, original_length)
        .unwrap();
    assert_eq!(
        local,
        Err(RegionSetTermRefRejection::Root(
            RegionRootValidationRejection::OwnerStorageMalformed
        ))
    );
    assert_eq!(
        standalone,
        Err(RegionSetTermProjectionRejection::OwnerStorageMalformed)
    );
    assert_fixture_map_projection(
        standalone_term(&owner, map)
            .bounded_map_pairs(5, 2)
            .unwrap(),
    );
    owner.close();
}

#[test]
fn local_and_standalone_binary_size_refuse_malformed_cold_geometry() {
    let domain = Domain::new();
    let (mut owner, roots) = active_writers_fixture(&domain, 1, 1);
    let binary = roots[0];
    let original_length = owner.corrupt_cold_length_for_test(1).unwrap();
    assert!(matches!(
        LiveB5Source::open(&owner),
        Err(B5RelocationRejection::Source(
            B5ProjectionRejection::AllocationExtentMismatch
        ))
    ));

    let local = owner.with_owner_term_read_loan(|loan| {
        loan.with_term_ref(binary, |term| term.bitstring_referenced_byte_size())
    });
    let standalone = standalone_term(&owner, binary).bitstring_referenced_byte_size();
    owner
        .restore_cold_length_for_test(1, original_length)
        .unwrap();
    assert_eq!(
        local,
        Err(RegionSetTermRefRejection::Root(
            RegionRootValidationRejection::OwnerStorageMalformed
        ))
    );
    assert_eq!(
        standalone,
        Err(RegionSetTermProjectionRejection::OwnerStorageMalformed)
    );
    assert_eq!(
        standalone_term(&owner, binary).bitstring_referenced_byte_size(),
        Ok(Some(ACTIVE_WRITER_CAPACITY as u64))
    );
    owner.close();
}

#[test]
fn active_writer_pin_prevalidates_unrelated_cold_slots_before_mutation() {
    let domain = Domain::new();
    let (mut owner, _) = active_writers_fixture(&domain, 1, 1);
    let original_length = owner.corrupt_cold_length_for_test(1).unwrap();

    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        owner.pin_active_writable_slots(&[0]);
    }));
    assert!(result.is_err());
    owner
        .restore_cold_length_for_test(1, original_length)
        .unwrap();

    let source = LiveB5Source::open_region_set_detach(&owner).unwrap();
    let one_based_slot = NonZeroU32::new(1).unwrap();
    let reference = owner
        .descriptor_reference_in_source(one_based_slot, Some(&source))
        .unwrap();
    let ResidentDescriptorView::BinaryLease(descriptor) = owner
        .project_descriptor_in_source(reference, Some(&source))
        .unwrap()
    else {
        panic!("the selected active writer remains a binary lease")
    };
    assert!(descriptor.writable_active);
    assert_eq!(descriptor.writable_epoch, 1);
    owner.close();
}

#[test]
fn detaching_multiple_active_writers_pins_each_epoch_and_keeps_windows_readable() {
    let domain = Domain::new();
    let (mut owner, roots) = active_writers_fixture(&domain, 4, 12);
    for root in &roots {
        let state = active_writable_state(&owner, *root);
        assert_eq!(state.0, Some(1));
        assert!(state.2 && state.3);
    }

    let commit = owner
        .detach_fragment_root_batch_for_test(&domain.lease, &roots)
        .result
        .unwrap();
    assert_eq!(commit.active_writable_slots.as_ref(), &[0, 1, 2, 3]);
    let mut expected_bytes = vec![0xa5; usize::try_from(ACTIVE_WRITER_BITS.div_ceil(8)).unwrap()];
    let tail_bits = usize::try_from(ACTIVE_WRITER_BITS % 8).unwrap();
    if tail_bits != 0 {
        *expected_bytes.last_mut().unwrap() &= u8::MAX << (8 - tail_bits);
    }
    for (index, root) in roots.iter().copied().enumerate() {
        let state = active_writable_state(&owner, root);
        assert_eq!(state.0, Some(1), "writer {index} keeps its published epoch");
        assert!(!state.2 && !state.3);
        assert_eq!(state.5, expected_bytes);
    }
    drop(commit);
    owner.close();
}

#[test]
fn literal_area_hamt_bounded_map_pairs_use_rooted_cursor() {
    const PAIR_COUNT: usize = 40;

    let domain = Domain::new();
    let map = EtfTerm::Map(
        (0..PAIR_COUNT)
            .map(|key| {
                (
                    EtfTerm::SmallInteger(u8::try_from(key).unwrap()),
                    EtfTerm::SmallInteger(u8::try_from(key + 100).unwrap()),
                )
            })
            .collect(),
    );
    let literal = EtfTerm::Tuple(vec![
        EtfTerm::SmallInteger(253),
        map,
        EtfTerm::SmallInteger(254),
    ]);
    let cohort = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&literal)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    cohort.enable_literal_area_admission_for_test();

    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let tuple = owner
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([]),
            prepare_module_literal_batch(&cohort, &[0], &domain.lease),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap()
        .exported_roots[0];
    let map = owner
        .with_owner_term_ref(tuple, |term| {
            term.tuple_element_word(1)
                .unwrap()
                .expect("the tuple contains the selected map")
        })
        .unwrap();
    let DecodedExecutionWord::External(reference) = map.decode().unwrap() else {
        panic!("the nested map keeps its literal-area binding");
    };
    assert!(reference.word_offset() > 0);

    let source = LiveRegionSemanticSource::new(&owner, map).unwrap();
    let SemanticValue::Object(object) = source.root_value().unwrap() else {
        panic!("the selected literal is a map");
    };
    let (root, observed_count) = source.direct_hamt_root(object).unwrap().unwrap();
    assert!(matches!(root, DirectHamtNodeRef::LiteralArea { .. }));
    assert_eq!(observed_count, PAIR_COUNT);

    let before = owner_projection_state(&owner);
    let limited = owner
        .with_owner_term_ref(map, |term| term.bounded_map_pairs(PAIR_COUNT - 1, 0))
        .unwrap()
        .unwrap();
    assert!(matches!(
        limited,
        RegionSetBoundedMapProjection::Limit {
            pair_count: PAIR_COUNT
        }
    ));
    assert_eq!(owner_projection_state(&owner), before);

    let RegionSetBoundedMapProjection::Pairs(mut pairs) = owner
        .with_owner_term_ref(map, |term| term.bounded_map_pairs(PAIR_COUNT, 0))
        .unwrap()
        .unwrap()
    else {
        panic!("the pair limit admits the complete map");
    };
    pairs.sort_by_key(|(key, _)| match key {
        LexicalBoundedMapField::Small(key) => *key,
        _ => panic!("the fixture uses small integer keys"),
    });
    let expected = (0..PAIR_COUNT)
        .map(|key| {
            (
                LexicalBoundedMapField::Small(i64::try_from(key).unwrap()),
                LexicalBoundedMapField::Small(i64::try_from(key + 100).unwrap()),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(pairs, expected);
    assert_eq!(owner_projection_state(&owner), before);
    owner.close();
}

fn literal_area_map_pair_fixture(
    domain: &Domain,
    maps: [EtfTerm; 2],
) -> (RegionSetOwner, [ExecutionWord; 2]) {
    let [first, second] = maps;
    let literal = EtfTerm::Tuple(vec![
        EtfTerm::SmallInteger(253),
        first,
        second,
        EtfTerm::SmallInteger(254),
    ]);
    let cohort = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&literal)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    cohort.enable_literal_area_admission_for_test();

    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let tuple = owner
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([]),
            prepare_module_literal_batch(&cohort, &[0], &domain.lease),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap()
        .exported_roots[0];
    assert!(matches!(
        literal_area_etf_small_next(&owner, tuple, &mut RegionSetEtfEncodeMapCursor::default(),),
        Err(RegionSetTermProjectionRejection::OwnerStorageMalformed)
    ));
    let maps = owner
        .with_owner_term_ref(tuple, |term| {
            [
                term.tuple_element_word(1).unwrap().unwrap(),
                term.tuple_element_word(2).unwrap().unwrap(),
            ]
        })
        .unwrap();
    for map in maps {
        let DecodedExecutionWord::External(reference) = map.decode().unwrap() else {
            panic!("the nested map keeps its literal-area binding");
        };
        assert!(reference.word_offset() > 0);
    }
    (owner, maps)
}

fn literal_area_small_map_pairs(owner: &RegionSetOwner, map: ExecutionWord) -> Vec<(i64, i64)> {
    let mut pairs = Vec::new();
    let visited = owner
        .with_owner_term_ref(map, |term| {
            term.visit_map_entries(|key, value| {
                pairs.push((
                    key.as_small().expect("small map key"),
                    value.as_small().expect("small map value"),
                ));
                true
            })
            .unwrap()
        })
        .unwrap();
    assert_eq!(visited, Some(pairs.len()));
    pairs
}

fn literal_area_private_hamt_word(owner: &RegionSetOwner, map: ExecutionWord) -> ExecutionWord {
    let source = LiveB5Source::open_region_set_detach(owner).unwrap();
    let DecodedExecutionWord::External(reference) = map.decode().unwrap() else {
        panic!("the nested map keeps its literal-area binding");
    };
    let location = RelocationWordLocation::Root(0);
    let kind = LiteralAreaMapAllocationView::public_root_kind(&source, reference, location)
        .unwrap()
        .expect("the public Area root is a map head");
    assert!(matches!(kind, DirectMapAllocationKind::HamtHead { .. }));
    let head = LiteralAreaMapAllocationView::at(&source, reference, kind, location).unwrap();
    let LiteralAreaMapAllocationField::PrivateMapLink {
        reference: private_reference,
        ..
    } = head.field_at(3, location).unwrap().unwrap()
    else {
        panic!("the HAMT head retains a typed private child");
    };
    ExecutionWord::external(
        private_reference.kind(),
        private_reference.owner_slot(),
        private_reference.word_offset(),
    )
    .unwrap()
}

fn literal_area_etf_small_next(
    owner: &RegionSetOwner,
    map: ExecutionWord,
    cursor: &mut RegionSetEtfEncodeMapCursor,
) -> Result<Option<(i64, i64)>, RegionSetTermProjectionRejection> {
    owner.with_owner_term_read_loan(|reader| {
        let source = reader.etf_encode_source(map)?;
        let Some((key, value)) = reader.etf_encode_map_next(&source, cursor)? else {
            return Ok(None);
        };
        let key = reader
            .etf_encode_small(&key)?
            .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        let value = reader
            .etf_encode_small(&value)?
            .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        Ok(Some((key, value)))
    })
}

fn check_literal_area_etf_stream(
    domain: &Domain,
    owner: &mut RegionSetOwner,
    map: ExecutionWord,
    foreign_map: ExecutionWord,
    reverse_expected: bool,
) {
    let mut expected = literal_area_small_map_pairs(owner, map);
    if reverse_expected {
        expected.reverse();
    }
    assert!(expected.len() >= 2);

    let mut cursor = RegionSetEtfEncodeMapCursor::default();
    assert_eq!(
        literal_area_etf_small_next(owner, map, &mut cursor).unwrap(),
        Some(expected[0])
    );
    if reverse_expected {
        let private_map = literal_area_private_hamt_word(owner, map);
        let mut private_cursor = RegionSetEtfEncodeMapCursor::default();
        assert!(matches!(
            literal_area_etf_small_next(owner, private_map, &mut private_cursor),
            Err(RegionSetTermProjectionRejection::OwnerStorageMalformed)
        ));
        assert!(matches!(
            literal_area_etf_small_next(owner, private_map, &mut cursor),
            Err(RegionSetTermProjectionRejection::OwnerStorageMalformed)
        ));
    }
    assert!(matches!(
        literal_area_etf_small_next(owner, foreign_map, &mut cursor),
        Err(RegionSetTermProjectionRejection::OwnerStorageMalformed)
    ));
    for pair in expected.iter().skip(1).copied() {
        assert_eq!(
            literal_area_etf_small_next(owner, map, &mut cursor).unwrap(),
            Some(pair)
        );
    }
    assert!(
        literal_area_etf_small_next(owner, map, &mut cursor)
            .unwrap()
            .is_none()
    );
    assert!(
        literal_area_etf_small_next(owner, map, &mut cursor)
            .unwrap()
            .is_none()
    );

    let mut stale_cursor = RegionSetEtfEncodeMapCursor::default();
    assert_eq!(
        literal_area_etf_small_next(owner, map, &mut stale_cursor).unwrap(),
        Some(expected[0])
    );
    let mut roots = [map];
    owner
        .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Full, &mut roots)
        .unwrap();
    assert_eq!(roots[0], map, "the map coordinate survives Full collection");
    assert!(matches!(
        literal_area_etf_small_next(owner, roots[0], &mut stale_cursor),
        Err(RegionSetTermProjectionRejection::OwnerStorageMalformed)
    ));
}

#[test]
fn literal_area_flat_etf_map_streams_reordered_pairs_and_rejects_stale_cursors() {
    let domain = Domain::new();
    let flat = EtfTerm::Map(vec![
        (EtfTerm::SmallInteger(2), EtfTerm::SmallInteger(120)),
        (EtfTerm::SmallInteger(0), EtfTerm::SmallInteger(100)),
        (EtfTerm::SmallInteger(1), EtfTerm::SmallInteger(110)),
    ]);
    let other_flat = EtfTerm::Map(vec![
        (EtfTerm::SmallInteger(5), EtfTerm::SmallInteger(150)),
        (EtfTerm::SmallInteger(4), EtfTerm::SmallInteger(140)),
    ]);
    let (mut owner, [map, foreign_map]) =
        literal_area_map_pair_fixture(&domain, [flat, other_flat]);
    check_literal_area_etf_stream(&domain, &mut owner, map, foreign_map, false);
    owner.close();
}

#[test]
fn literal_area_hamt_etf_streams_reverse_pairs_across_fresh_read_loans() {
    const PAIR_COUNT: usize = 40;

    let domain = Domain::new();
    let hamt = EtfTerm::Map(
        (0..PAIR_COUNT)
            .map(|key| {
                (
                    EtfTerm::SmallInteger(u8::try_from(key).unwrap()),
                    EtfTerm::SmallInteger(u8::try_from(key + 100).unwrap()),
                )
            })
            .collect(),
    );
    let other_hamt = EtfTerm::Map(
        (PAIR_COUNT..PAIR_COUNT + 33)
            .map(|key| {
                (
                    EtfTerm::SmallInteger(u8::try_from(key).unwrap()),
                    EtfTerm::SmallInteger(u8::try_from(key + 100).unwrap()),
                )
            })
            .collect(),
    );
    let (mut owner, [map, foreign_map]) =
        literal_area_map_pair_fixture(&domain, [hamt, other_hamt]);
    check_literal_area_etf_stream(&domain, &mut owner, map, foreign_map, true);
    owner.close();
}
