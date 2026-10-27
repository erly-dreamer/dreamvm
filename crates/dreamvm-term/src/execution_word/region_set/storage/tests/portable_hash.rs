//! Portable hash tests.

use super::*;

#[test]
fn resident_portable_hash_capacity_refusal_and_cancel_preserve_exact_source() {
    let domain = Domain::new();
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            descriptor_capacity: 0,
        },
    )
    .unwrap();
    let source = ExecutionWord::small(-37).unwrap();
    let mut session = owner
        .start_portable_hash_session(&domain.lease, source, RegionSetPortableHashAlgorithm::Hash2)
        .unwrap();
    let first = owner
        .advance_portable_hash_session(&domain.lease, &mut session, 1)
        .unwrap();
    assert!(matches!(
        first,
        RegionSetPortableHashProgress::NeedCapacity {
            work_charged: 0,
            need: RegionSetPortableHashCapacityNeed::Traversal { required: 1 },
        }
    ));
    let repeated = owner
        .advance_portable_hash_session(&domain.lease, &mut session, 1)
        .unwrap();
    assert!(matches!(
        repeated,
        RegionSetPortableHashProgress::NeedCapacity {
            work_charged: 0,
            need: RegionSetPortableHashCapacityNeed::Traversal { required: 1 },
        }
    ));
    assert_eq!(session.root_count(), 1);
    assert_eq!(session.into_source(), source);

    let mut session = owner
        .start_portable_hash_session(&domain.lease, source, RegionSetPortableHashAlgorithm::Hash2)
        .unwrap();
    let actual = finish_resident_portable_hash_for_test(&owner, &domain.lease, &mut session);
    let expected = expected_portable_hash(
        PortableHashAlgorithm::Hash2,
        [PortableHashEvent::Integer(-37)],
    );
    assert_eq!(actual, expected);
    assert_eq!(session.into_source(), source);
    owner.close();
}

#[test]
fn resident_portable_hash_preserves_repeated_native_record_occurrences() {
    let domain = Domain::new();
    let first = atom_registry::intern_atom(&Atom::known("portable_hash_field_first"));
    let second = atom_registry::intern_atom(&Atom::known("portable_hash_field_second"));
    let (low, low_value, high, high_value) = if first.index() < second.index() {
        (first, 20, second, 10)
    } else {
        (second, 10, first, 20)
    };
    assert!(low.index() < high.index());
    let module = atom_registry::intern_atom(&Atom::known("portable_hash_module"));
    let name = atom_registry::intern_atom(&Atom::known("portable_hash_record"));
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let prepared = PreparedTermBuildPlan::build(0, |builder, _| {
        let module = builder.atom(module.atom().clone())?;
        let name = builder.atom(name.atom().clone())?;
        let high = builder.atom(high.atom().clone())?;
        let low = builder.atom(low.atom().clone())?;
        let fields = [
            (high, builder.small(high_value)?),
            (low, builder.small(low_value)?),
            (high, builder.small(high_value + 1)?),
            (low, builder.small(low_value + 1)?),
        ];
        let record = builder.native_record(module, name, true, &fields)?;
        builder.select_result(record)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let source = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            prepared,
        )
        .unwrap()
        .exported_root;
    let mut cancelled = owner
        .start_portable_hash_session(&domain.lease, source, RegionSetPortableHashAlgorithm::Hash2)
        .unwrap();
    loop {
        match owner
            .advance_portable_hash_session(&domain.lease, &mut cancelled, 1)
            .unwrap()
        {
            RegionSetPortableHashProgress::Pending { .. } if cancelled.root_count() > 1 => {
                break;
            }
            RegionSetPortableHashProgress::Pending { .. } => {}
            RegionSetPortableHashProgress::NeedCapacity { need, .. } => {
                cancelled.try_reserve_capacity(need).unwrap();
            }
            other => panic!("native-record cancellation setup returned {other:?}"),
        }
    }
    assert!(cancelled.root_count() > 1);
    assert_eq!(cancelled.into_source(), source);

    let mut session = owner
        .start_portable_hash_session(&domain.lease, source, RegionSetPortableHashAlgorithm::Hash2)
        .unwrap();
    let actual = finish_resident_portable_hash_for_test(&owner, &domain.lease, &mut session);
    let expected = expected_portable_hash(
        PortableHashAlgorithm::Hash2,
        [
            PortableHashEvent::BeginNativeRecord {
                module: module.atom().as_bytes(),
                name: name.atom().as_bytes(),
                exported: true,
                field_count: 4,
            },
            PortableHashEvent::NativeRecordField {
                name: high.atom().as_bytes(),
                atom_table_index: high.index(),
            },
            PortableHashEvent::NativeRecordField {
                name: low.atom().as_bytes(),
                atom_table_index: low.index(),
            },
            PortableHashEvent::NativeRecordField {
                name: high.atom().as_bytes(),
                atom_table_index: high.index(),
            },
            PortableHashEvent::NativeRecordField {
                name: low.atom().as_bytes(),
                atom_table_index: low.index(),
            },
            PortableHashEvent::NativeRecordValue {
                atom_table_index: low.index(),
            },
            PortableHashEvent::Integer(low_value),
            PortableHashEvent::NativeRecordValue {
                atom_table_index: low.index(),
            },
            PortableHashEvent::Integer(low_value + 1),
            PortableHashEvent::NativeRecordValue {
                atom_table_index: high.index(),
            },
            PortableHashEvent::Integer(high_value),
            PortableHashEvent::NativeRecordValue {
                atom_table_index: high.index(),
            },
            PortableHashEvent::Integer(high_value + 1),
            PortableHashEvent::End,
        ],
    );
    assert_eq!(actual, expected);
    assert_eq!(session.into_source(), source);
    let mut projected = ExecutionWord::small(99).unwrap();
    assert!(
        owner
            .project_owner_native_record_value_into(source, 3, &mut projected)
            .unwrap()
    );
    assert_eq!(projected, ExecutionWord::small(low_value + 1).unwrap());
    assert!(
        !owner
            .project_owner_native_record_value_into(source, 4, &mut projected)
            .unwrap()
    );
    assert_eq!(projected, ExecutionWord::small(low_value + 1).unwrap());
    let detached = owner
        .detach_fragment_root_batch_for_test(&domain.lease, &[source])
        .result
        .unwrap();
    let mut roots = detached.fragment.into_owned_roots().unwrap().into_terms();
    let mut cursor = OwnedTermVisitCursor::new_for_portable_hash(roots.next().unwrap());
    owner.close();
    let mut hash = PortableHashStream::new(PortableHashAlgorithm::Hash2);
    hash.try_reserve_events(16).unwrap();
    loop {
        match cursor
            .resume(&mut PortableHashVisitor { hash: &mut hash }, 1)
            .unwrap()
        {
            OwnedTermVisitCursorProgress::Pending { work_charged } => {
                assert_eq!(work_charged, 1)
            }
            OwnedTermVisitCursorProgress::NeedCapacity { required, .. } => {
                cursor.reserve_work_capacity(required).unwrap()
            }
            OwnedTermVisitCursorProgress::Ready { .. } => break,
        }
    }
    assert_eq!(hash.finish().unwrap(), expected);
    drop(cursor.into_source());
}

#[test]
fn resident_portable_hash_direct_hamt_survives_collection_and_reuses_snapshot_state() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let pairs = (0..40).map(|key| (key, key + 100)).collect::<Vec<_>>();
    let mut roots = Vec::new();
    let index =
        super::map_semantic::append_canonical_direct_map(&mut owner, &domain, &mut roots, &pairs);
    let source = roots[index];
    let mut session = owner
        .start_portable_hash_session(&domain.lease, source, RegionSetPortableHashAlgorithm::Hash2)
        .unwrap();
    let mut collected_semantic = false;
    let mut collected_descendants = false;
    let mut capacity_needs = Vec::new();
    let actual = loop {
        match owner
            .advance_portable_hash_session(&domain.lease, &mut session, 1)
            .unwrap()
        {
            RegionSetPortableHashProgress::Pending { work_charged } => {
                assert_eq!(work_charged, 1);
                if !collected_semantic
                    && session.maps.first().is_some_and(|frame| !frame.ready)
                    && !session.descendants.is_empty()
                {
                    collect_resident_portable_hash_for_test(
                        &mut owner,
                        &domain.lease,
                        &mut session,
                    );
                    collected_semantic = true;
                }
                if collected_semantic
                    && !collected_descendants
                    && session.maps.first().is_some_and(|frame| frame.ready)
                    && !session.descendants.is_empty()
                {
                    collect_resident_portable_hash_for_test(
                        &mut owner,
                        &domain.lease,
                        &mut session,
                    );
                    collected_descendants = true;
                }
            }
            RegionSetPortableHashProgress::NeedCapacity { work_charged, need } => {
                assert_eq!(work_charged, 0);
                capacity_needs.push(need);
                let root_count = session.root_count();
                let repeated = owner
                    .advance_portable_hash_session(&domain.lease, &mut session, 1)
                    .unwrap();
                assert!(matches!(
                    repeated,
                    RegionSetPortableHashProgress::NeedCapacity {
                        work_charged: 0,
                        need: repeated_need,
                    } if repeated_need == need
                ));
                assert_eq!(session.root_count(), root_count);
                session.try_reserve_capacity(need).unwrap();
            }
            RegionSetPortableHashProgress::NeedResidentSemanticRoot {
                work_charged,
                frame,
                need,
                placeholder_prepared,
            } => {
                assert_eq!(work_charged, 0);
                if !placeholder_prepared {
                    continue;
                }
                if !collected_semantic {
                    collect_resident_portable_hash_for_test(
                        &mut owner,
                        &domain.lease,
                        &mut session,
                    );
                    collected_semantic = true;
                }
                owner
                    .fulfill_portable_hash_resident_semantic_root(
                        &domain.lease,
                        &mut session,
                        frame,
                        &need,
                    )
                    .unwrap();
            }
            RegionSetPortableHashProgress::Ready { hash, .. } => break hash,
        }
    };
    assert!(collected_semantic);
    assert!(collected_descendants);
    assert_eq!(session.maps.len(), 1);
    assert!(session.maps[0].ready);
    assert!(session.maps[0].workspace.is_clear());
    assert!(session.maps[0].semantic_roots.is_empty());
    for expected in ["Traversal", "ResidentRoots", "MapFrames", "MapEntries"] {
        assert!(
            capacity_needs.iter().any(|need| matches!(
                (expected, need),
                (
                    "Traversal",
                    RegionSetPortableHashCapacityNeed::Traversal { .. }
                ) | (
                    "ResidentRoots",
                    RegionSetPortableHashCapacityNeed::ResidentRoots { .. }
                ) | (
                    "MapFrames",
                    RegionSetPortableHashCapacityNeed::MapFrames { .. }
                ) | (
                    "MapEntries",
                    RegionSetPortableHashCapacityNeed::MapEntries { .. }
                ) | (
                    "MapSemanticRoots",
                    RegionSetPortableHashCapacityNeed::MapSemanticRoots { .. },
                ) | (
                    "MapSchedule",
                    RegionSetPortableHashCapacityNeed::MapSchedule { .. }
                )
            )),
            "Direct progression must expose the {expected} capacity boundary"
        );
    }
    let mut events = vec![PortableHashEvent::BeginMap {
        pair_count: pairs.len(),
    }];
    for (key, value) in &pairs {
        events.push(PortableHashEvent::Integer(*key));
        events.push(PortableHashEvent::Integer(*value));
    }
    events.push(PortableHashEvent::End);
    let expected = expected_portable_hash(PortableHashAlgorithm::Hash2, events);
    assert_eq!(actual, expected);
    owner.close();
}

#[test]
fn resident_portable_hash_nested_occurrences_keep_root_roles_across_collection_and_transfer() {
    let domain = Domain::new();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let key = builder.small(3)?;
        let value = builder.small(30)?;
        let child = builder.canonical_map(
            &[(key, value)],
            CanonicalMapBuildBudget::new(1, 8, 1_000_000, 1 << 20),
        )?;
        let parent = builder.canonical_map(
            &[(child, child)],
            CanonicalMapBuildBudget::new(1, 8, 1_000_000, 1 << 20),
        )?;
        builder.select_result(parent)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let source = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap()
        .exported_root;
    let mut session = owner
        .start_portable_hash_session(&domain.lease, source, RegionSetPortableHashAlgorithm::Hash2)
        .unwrap();
    let mut transferred = false;
    let actual = loop {
        match owner
            .advance_portable_hash_session(&domain.lease, &mut session, 1)
            .unwrap()
        {
            RegionSetPortableHashProgress::Pending { work_charged } => {
                assert!(work_charged <= 1);
                if !transferred && session.descendants.len() >= 2 {
                    collect_resident_portable_hash_for_test(
                        &mut owner,
                        &domain.lease,
                        &mut session,
                    );
                    let root_count = session.root_count();
                    let forward = session
                        .prepare_owner_transfer_storage(&owner, &domain.lease)
                        .unwrap();
                    let transfer = session.into_prepared_owner_transfer(forward);
                    transfer
                        .validate_owner_restore(&owner, &domain.lease)
                        .unwrap();
                    let inverse = transfer
                        .prepare_owner_restore_storage(&owner, &domain.lease)
                        .unwrap();
                    session = transfer.into_prepared_owner_restore(inverse);
                    assert_eq!(session.root_count(), root_count);
                    transferred = true;
                }
            }
            RegionSetPortableHashProgress::NeedCapacity { need, .. } => {
                let roots = session.root_count();
                assert!(
                    matches!(owner.advance_portable_hash_session(&domain.lease, &mut session, 1).unwrap(),
                    RegionSetPortableHashProgress::NeedCapacity { need: repeated, .. } if repeated == need)
                );
                assert_eq!(session.root_count(), roots);
                session.try_reserve_capacity(need).unwrap();
            }
            RegionSetPortableHashProgress::NeedResidentSemanticRoot {
                placeholder_prepared: false,
                ..
            } => {}
            RegionSetPortableHashProgress::NeedResidentSemanticRoot {
                frame,
                need,
                placeholder_prepared: true,
                ..
            } => {
                collect_resident_portable_hash_for_test(&mut owner, &domain.lease, &mut session);
                let forward = session
                    .prepare_owner_transfer_storage(&owner, &domain.lease)
                    .unwrap();
                let transfer = session.into_prepared_owner_transfer(forward);
                transfer
                    .validate_owner_restore(&owner, &domain.lease)
                    .unwrap();
                let inverse = transfer
                    .prepare_owner_restore_storage(&owner, &domain.lease)
                    .unwrap();
                session = transfer.into_prepared_owner_restore(inverse);

                // Fulfill through the real complete-inventory ordinals, rather
                // than the direct frame helper, so a misplaced prefix would
                // overwrite a live descendant and change the final hash.
                let admission = session
                    .prepare_semantic_root_admission(frame, &need)
                    .unwrap();
                let mut roots = Vec::with_capacity(session.root_count());
                session.visit_roots_mut(|root| roots.push(*root));
                let source = roots[admission.source_ordinal()];
                owner
                    .fulfill_map_update_resident_semantic_root(
                        &domain.lease,
                        source,
                        admission.generation(),
                        0,
                        admission.need(),
                        &mut roots[admission.target_ordinal()],
                    )
                    .unwrap();
                let mut roots = roots.into_iter();
                session.visit_roots_mut(|root| *root = roots.next().unwrap());
                assert!(roots.next().is_none());
                session.finish_semantic_root_admission(admission).unwrap();
            }
            RegionSetPortableHashProgress::Ready { hash, .. } => break hash,
        }
    };
    assert!(
        transferred,
        "live descendant roots survive collection and transfer"
    );
    assert!(
        session.maps.is_empty(),
        "Direct Flat maps use their own traversal"
    );
    let expected = expected_portable_hash(
        PortableHashAlgorithm::Hash2,
        [
            PortableHashEvent::BeginMap { pair_count: 1 },
            PortableHashEvent::BeginMap { pair_count: 1 },
            PortableHashEvent::Integer(3),
            PortableHashEvent::Integer(30),
            PortableHashEvent::End,
            PortableHashEvent::BeginMap { pair_count: 1 },
            PortableHashEvent::Integer(3),
            PortableHashEvent::Integer(30),
            PortableHashEvent::End,
            PortableHashEvent::End,
        ],
    );
    assert_eq!(actual, expected);
    assert!(
        owner
            .with_term_ref(&domain.lease, session.into_source(), |_| ())
            .is_ok()
    );
    owner.close();
}

#[test]
fn resident_portable_hash_crosses_an_immutable_literal_area() {
    let domain = Domain::new();
    let before = domain.lease.fragment_lifecycle_snapshot_for_test();
    let literal = EtfTerm::Map(vec![(
        EtfTerm::Tuple(vec![
            EtfTerm::SmallInteger(1),
            EtfTerm::SmallInteger(2),
            EtfTerm::SmallInteger(3),
        ]),
        EtfTerm::SmallInteger(10),
    )]);
    let cohort = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&literal)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    cohort.enable_literal_area_admission_for_test();
    let activated = domain.lease.fragment_lifecycle_snapshot_for_test();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let mut installed = owner
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([]),
            prepare_module_literal_batch(&cohort, &[0], &domain.lease),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let source = installed.exported_roots[0];
    assert!(matches!(
        source.decode().unwrap(),
        DecodedExecutionWord::External(_)
    ));
    drop(std::mem::take(&mut installed.literal_area_admissions));
    drop(cohort);
    let mut session = owner
        .start_portable_hash_session(&domain.lease, source, RegionSetPortableHashAlgorithm::Hash2)
        .unwrap();
    let mut saw_immutable_capacity = false;
    let actual = loop {
        match owner
            .advance_portable_hash_session(&domain.lease, &mut session, 1)
            .unwrap()
        {
            RegionSetPortableHashProgress::Pending { work_charged } => {
                assert_eq!(work_charged, 1);
            }
            RegionSetPortableHashProgress::NeedCapacity { work_charged, need } => {
                assert_eq!(work_charged, 0);
                saw_immutable_capacity |= matches!(
                    need,
                    RegionSetPortableHashCapacityNeed::ImmutableSource { .. }
                );
                session.try_reserve_capacity(need).unwrap();
            }
            RegionSetPortableHashProgress::NeedResidentSemanticRoot { .. } => {
                panic!("the immutable area must not request a resident semantic root")
            }
            RegionSetPortableHashProgress::Ready { hash, .. } => break hash,
        }
    };
    assert!(saw_immutable_capacity);
    assert_eq!(
        actual,
        expected_portable_hash(
            PortableHashAlgorithm::Hash2,
            [
                PortableHashEvent::BeginMap { pair_count: 1 },
                PortableHashEvent::BeginTuple { arity: 3 },
                PortableHashEvent::Integer(1),
                PortableHashEvent::Integer(2),
                PortableHashEvent::Integer(3),
                PortableHashEvent::End,
                PortableHashEvent::Integer(10),
                PortableHashEvent::End,
            ],
        )
    );
    assert_eq!(
        domain
            .lease
            .fragment_lifecycle_snapshot_for_test()
            .live_registrations,
        before.live_registrations + 1
    );
    assert_eq!(session.into_source(), source);
    owner.close();
    let retired = domain.lease.fragment_lifecycle_snapshot_for_test();
    assert_eq!(retired.live_registrations, before.live_registrations);
    assert_eq!(retired.retirements, activated.retirements + 1);
}

#[test]
fn canonical_empty_tuple_portable_hash_uses_tuple_events() {
    let domain = Domain::new();
    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let root = ExecutionWord::empty_tuple();
    for (algorithm, oracle) in [
        (
            RegionSetPortableHashAlgorithm::Hash2,
            PortableHashAlgorithm::Hash2,
        ),
        (
            RegionSetPortableHashAlgorithm::Legacy,
            PortableHashAlgorithm::Legacy,
        ),
    ] {
        let mut session = owner
            .start_portable_hash_session(&domain.lease, root, algorithm)
            .unwrap();
        let actual = finish_resident_portable_hash_for_test(&owner, &domain.lease, &mut session);
        let expected = expected_portable_hash(
            oracle,
            [
                PortableHashEvent::BeginTuple { arity: 0 },
                PortableHashEvent::End,
            ],
        );
        assert_eq!(actual, expected);
    }
    owner.close();
}
