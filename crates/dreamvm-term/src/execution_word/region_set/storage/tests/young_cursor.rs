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
