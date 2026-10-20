//! Local published-source opener experiments and regression laws.

use super::*;

const ACTIVE_WRITER_CAPACITY: usize = 128;
const ACTIVE_WRITER_BITS: u64 = 101;

fn bounded_map_fixture(
    domain: &Domain,
    unrelated_cold_slots: usize,
) -> (RegionSetOwner, ExecutionWord) {
    // Keep a small address-like tuple in the immutable Store, and add a
    // resident overlay value that points to a nested FlatMap. The latter
    // exercises the candidate's borrowed-source compound projection without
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
            let byte_offset = source
                .direct
                .young_words_offset
                .checked_add(index.checked_mul(size_of::<ObjectStorageWord>()).unwrap())
                .unwrap();
            // SAFETY: the selected boxed start and its in-allocation word
            // address were checked against this live owner source.
            let pointer = unsafe {
                NonNull::new_unchecked(
                    source
                        .base
                        .as_ptr()
                        .add(byte_offset)
                        .cast::<ObjectStorageWord>(),
                )
            };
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

fn digest_step(digest: u64, word: u64) -> u64 {
    (digest ^ word).wrapping_mul(0x100_0000_01b3)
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

fn measurement_usize(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

#[test]
fn local_map_projection_skips_unrelated_malformed_cold_slot_but_standalone_does_not() {
    let domain = Domain::new();
    let (mut owner, map) = bounded_map_fixture(&domain, 1);
    let original_locator = owner.corrupt_descriptor_locator_for_test(0).unwrap();

    #[cfg(feature = "test-observability")]
    crate::storage_access_observation::reset();
    let local = owner.with_owner_term_read_loan(|loan| {
        loan.with_term_ref(map, |term| term.bounded_map_pairs(5, 2))
            .unwrap()
    });
    #[cfg(feature = "test-observability")]
    assert_eq!(
        crate::storage_access_observation::snapshot().source_openings,
        if cfg!(dreamvm_active_local_opener_candidate) {
            1
        } else {
            2
        }
    );

    let standalone = standalone_term(&owner, map).bounded_map_pairs(5, 2);
    owner
        .restore_descriptor_locator_for_test(0, original_locator)
        .unwrap();
    #[cfg(all(test, dreamvm_active_local_opener_candidate))]
    assert_fixture_map_projection(local.unwrap());
    #[cfg(not(all(test, dreamvm_active_local_opener_candidate)))]
    assert_eq!(
        local,
        Err(RegionSetTermProjectionRejection::OwnerStorageMalformed)
    );
    assert_eq!(
        standalone,
        Err(RegionSetTermProjectionRejection::OwnerStorageMalformed)
    );
    owner.close();
}

#[test]
fn local_binary_size_reuses_source_and_standalone_retains_full_open_refusal() {
    let domain = Domain::new();
    let (mut owner, roots) = active_writers_fixture(&domain, 1, 1);
    let binary = roots[0];
    let original_locator = owner.corrupt_descriptor_locator_for_test(1).unwrap();

    #[cfg(feature = "test-observability")]
    crate::storage_access_observation::reset();
    let local = owner.with_owner_term_read_loan(|loan| {
        loan.with_term_ref(binary, |term| term.bitstring_referenced_byte_size())
            .unwrap()
    });
    #[cfg(feature = "test-observability")]
    let source_openings = crate::storage_access_observation::snapshot().source_openings;
    let standalone = standalone_term(&owner, binary).bitstring_referenced_byte_size();
    owner
        .restore_descriptor_locator_for_test(1, original_locator)
        .unwrap();
    #[cfg(all(test, dreamvm_active_local_opener_candidate))]
    assert_eq!(local, Ok(Some(ACTIVE_WRITER_CAPACITY as u64)));
    #[cfg(not(all(test, dreamvm_active_local_opener_candidate)))]
    assert_eq!(
        local,
        Err(RegionSetTermProjectionRejection::OwnerStorageMalformed)
    );
    #[cfg(feature = "test-observability")]
    assert_eq!(
        source_openings,
        if cfg!(dreamvm_active_local_opener_candidate) {
            1
        } else {
            2
        }
    );
    assert_eq!(
        standalone,
        Err(RegionSetTermProjectionRejection::OwnerStorageMalformed)
    );
    owner.close();
}

#[test]
fn active_writer_pin_prevalidates_unrelated_cold_slots_before_mutation() {
    let domain = Domain::new();
    let (mut owner, _) = active_writers_fixture(&domain, 1, 1);
    let original_locator = owner.corrupt_descriptor_locator_for_test(1).unwrap();

    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        owner.pin_active_writable_slots(&[0]);
    }));
    assert!(result.is_err());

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
    drop(source);
    owner
        .restore_descriptor_locator_for_test(1, original_locator)
        .unwrap();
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
        .detach_fragment_root_batch(&domain.lease, &roots)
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
#[ignore = "fixed-work local published-source comparison"]
fn measure_local_published_opener_baseline_or_candidate() {
    let workload =
        std::env::var("DREAMVM_LOCAL_OPENER_WORKLOAD").unwrap_or_else(|_| "map".to_owned());
    let cold_slots = measurement_usize("DREAMVM_LOCAL_OPENER_COLD_SLOTS", 64);
    let repetitions = measurement_usize("DREAMVM_LOCAL_OPENER_REPETITIONS", 4096);
    assert!(cold_slots <= 4096, "cold occupancy remains bounded");
    assert!(repetitions > 0, "measurement needs at least one operation");
    let domain = Domain::new();
    let mut digest = 0xcbf2_9ce4_8422_2325;
    #[cfg(feature = "test-observability")]
    let mut source_openings = 0_u64;

    match workload.as_str() {
        "map" => {
            let (owner, map) = bounded_map_fixture(&domain, cold_slots);
            #[cfg(feature = "test-observability")]
            crate::storage_access_observation::reset();
            owner.with_owner_term_read_loan(|loan| {
                for _ in 0..repetitions {
                    let observed = loan
                        .with_term_ref(map, |term| term.bounded_map_pairs(5, 2))
                        .unwrap()
                        .unwrap();
                    assert_fixture_map_projection(observed);
                    digest = digest_step(digest, 5);
                }
            });
            #[cfg(feature = "test-observability")]
            {
                source_openings = crate::storage_access_observation::snapshot().source_openings;
            }
            owner.close();
        }
        "binary-size" => {
            let (owner, roots) = active_writers_fixture(&domain, 1, cold_slots);
            let binary = roots[0];
            #[cfg(feature = "test-observability")]
            crate::storage_access_observation::reset();
            owner.with_owner_term_read_loan(|loan| {
                for _ in 0..repetitions {
                    let size = loan
                        .with_term_ref(binary, |term| term.bitstring_referenced_byte_size())
                        .unwrap()
                        .unwrap();
                    assert_eq!(size, Some(ACTIVE_WRITER_CAPACITY as u64));
                    digest = digest_step(digest, size.unwrap());
                }
            });
            #[cfg(feature = "test-observability")]
            {
                source_openings = crate::storage_access_observation::snapshot().source_openings;
            }
            owner.close();
        }
        "writers" => {
            const WRITER_COUNT: usize = 4;
            let mut final_owner = None;
            let mut final_slots = Box::<[usize]>::default();
            for iteration in 0..repetitions {
                let (mut owner, roots) = active_writers_fixture(&domain, WRITER_COUNT, cold_slots);
                #[cfg(feature = "test-observability")]
                crate::storage_access_observation::reset();
                let commit = owner
                    .detach_fragment_root_batch(&domain.lease, &roots)
                    .unwrap();
                assert_eq!(commit.active_writable_slots.len(), WRITER_COUNT);
                for slot in commit.active_writable_slots.iter().copied() {
                    digest = digest_step(digest, slot as u64);
                }
                digest = digest_step(digest, iteration as u64);
                #[cfg(feature = "test-observability")]
                {
                    source_openings +=
                        crate::storage_access_observation::snapshot().source_openings;
                }
                if iteration + 1 == repetitions {
                    final_slots = commit.active_writable_slots.clone();
                    final_owner = Some((owner, roots, commit));
                } else {
                    drop(commit);
                    owner.close();
                }
            }
            let (owner, roots, commit) = final_owner.expect("at least one writer transaction ran");
            assert_eq!(final_slots.as_ref(), &[0, 1, 2, 3]);
            for root in roots.iter().copied() {
                let state = active_writable_state(&owner, root);
                assert_eq!(state.0, Some(1));
                assert_eq!(state.1, 1);
                assert!(!state.2 && !state.3);
                let mut expected_bytes =
                    vec![0xa5; usize::try_from(ACTIVE_WRITER_BITS.div_ceil(8)).unwrap()];
                let tail_bits = usize::try_from(ACTIVE_WRITER_BITS % 8).unwrap();
                if tail_bits != 0 {
                    *expected_bytes.last_mut().unwrap() &= u8::MAX << (8 - tail_bits);
                }
                assert_eq!(state.5, expected_bytes);
            }
            drop(commit);
            owner.close();
        }
        _ => panic!("unknown local opener workload: {workload}"),
    }

    println!(
        "workload={workload} cold_slots={cold_slots} repetitions={repetitions} work_digest={digest:016x}"
    );
    #[cfg(feature = "test-observability")]
    println!("storage_source_openings={source_openings}");
}
