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
