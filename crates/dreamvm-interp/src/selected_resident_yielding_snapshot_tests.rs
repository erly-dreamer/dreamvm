use core::num::NonZeroU64;

use super::{
    ResidentYieldingBif, ResidentYieldingMapSnapshotSlab, ResidentYieldingMapSnapshotSlot,
    ResidentYieldingPortableHash, ResidentYieldingRootSlab, ResidentYieldingRootSlot,
    ResidentYieldingSemanticPair,
};
use dreamvm_error::{
    YieldingMapSnapshotDirection, YieldingMapSnapshotRole, YieldingResumeFailure, YieldingRootId,
};

fn root(slot: usize) -> YieldingRootId {
    YieldingRootId::from_resident_parts(NonZeroU64::new(7).unwrap(), slot, NonZeroU64::MIN)
}

#[test]
fn dynamic_snapshot_retirement_rejects_stale_ids_and_reuses_nonwrapping_generation() {
    let mut slab = ResidentYieldingMapSnapshotSlab {
        wrapper_generation: NonZeroU64::new(7).unwrap(),
        slots: Vec::new(),
    };
    let first = slab
        .open(
            root(0),
            YieldingMapSnapshotDirection::Reverse,
            YieldingMapSnapshotRole::Association,
            dreamvm_error::YieldingMapSnapshotOrder::ExactKey,
        )
        .unwrap();
    assert_eq!(
        slab.open(
            root(0),
            YieldingMapSnapshotDirection::Forward,
            YieldingMapSnapshotRole::Key,
            dreamvm_error::YieldingMapSnapshotOrder::ExactKey,
        ),
        Err(YieldingResumeFailure::InvalidRoot)
    );
    assert_eq!(slab.retire(first), Ok(root(0)));
    assert_eq!(slab.retire(first), Err(YieldingResumeFailure::InvalidRoot));

    let second = slab
        .open(
            root(1),
            YieldingMapSnapshotDirection::Forward,
            YieldingMapSnapshotRole::Value,
            dreamvm_error::YieldingMapSnapshotOrder::ExactKey,
        )
        .unwrap();
    assert_ne!(first, second);
    assert_eq!(
        slab.validate(first),
        Err(YieldingResumeFailure::InvalidRoot)
    );
    assert_eq!(slab.retire(second), Ok(root(1)));
}

#[test]
fn snapshot_collection_authority_uses_occupied_root_ordinals_across_holes() {
    let proof = dreamvm_term::execution_word_proof();
    let mut wrapper = ResidentYieldingBif {
        encode_fence: None,
        continuation: None,
        roots: ResidentYieldingRootSlab::from_slots(
            NonZeroU64::new(7).unwrap(),
            vec![
                ResidentYieldingRootSlot::new(NonZeroU64::MIN, Some(proof.small(10).unwrap())),
                ResidentYieldingRootSlot::new(NonZeroU64::MIN, None),
                ResidentYieldingRootSlot::new(NonZeroU64::MIN, Some(proof.small(20).unwrap())),
            ],
        )
        .unwrap(),
        origin: None,
        trace_origin: None,
        match_spec_origin: None,
        match_spec_diagnostic_origin: None,
        map_snapshots: ResidentYieldingMapSnapshotSlab {
            wrapper_generation: NonZeroU64::new(7).unwrap(),
            slots: vec![ResidentYieldingMapSnapshotSlot {
                generation: NonZeroU64::new(3).unwrap(),
                map: Some(root(2)),
                direction: YieldingMapSnapshotDirection::Forward,
                role: YieldingMapSnapshotRole::Association,
                checkpoint: dreamvm_term::RegionSetPersistentMapSnapshotCheckpoint::initial(),
                position: 0,
                order: dreamvm_term::PreparedResidentMapSnapshotOrder::ExactKey,
                semantic_roots: vec![proof.small(30).unwrap()],
                semantic_root_admission: None,
                semantics: dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspace::new(),
                ready_entry: None,
                ready_has_more: None,
                postcollection_source_category_ordinal: None,
            }],
        },
        semantic_pair: ResidentYieldingSemanticPair::new(),
        portable_hash: ResidentYieldingPortableHash::new(),
        trace_change: None,
        trace_admission: None,
        trace_admission_retry: None,
        parked_purpose: None,
        _thread_bound: core::marker::PhantomData,
    };
    let mut visited = 0_usize;
    let mut retained = None;
    wrapper.visit_roots_mut(
        |_| visited += 1,
        |generation, source, semantic_start, semantic_len, _| {
            retained = Some((generation, source, semantic_start, semantic_len));
        },
        |_, _, _, _, _, _| {},
    );
    assert_eq!(visited, 3);
    assert_eq!(retained, Some((3, 1, 2, 1)));
    assert_eq!(
        wrapper.map_snapshots.slots[0].postcollection_source_category_ordinal,
        Some(1)
    );

    // A ready association owns semantic K/V roles separately from the
    // local accumulator, even when their numeric slot indices overlap.
    use core::convert::Infallible;
    use dreamvm_term::{PreparedTermBuildPlan, TermBuildRootMap, atom_registry};
    let domain = dreamvm_term::VmIdentityDomain::new();
    let pid = domain.mint_pid(17, 0).unwrap();
    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(domain);
    let (_owner, lease) = runtime.claim_term_domain_owner().unwrap();
    let literals = lease
        .activate_module_literal_image(
            &[dreamvm_term::ModuleLiteralInput::etf(&erly_etf::Term::Nil)],
            dreamvm_term::ModuleLiteralActivationIdentity::new(NonZeroU64::MIN, NonZeroU64::MIN),
            |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let capability = literals.lexical_semantic_capability();
    let mut heap = dreamvm_gc::ProcessHeap::new_in_term_domain(&lease).unwrap();
    // Exact-key ordering of a HAMT descends through its tuple keys. The
    // resulting need must use the snapshot semantic namespace, not role zero.
    let nested_literal = erly_etf::Term::Map(
        (0..33)
            .map(|key| {
                let integer = erly_etf::Term::SmallInteger(key);
                (erly_etf::Term::Tuple(vec![integer.clone()]), integer)
            })
            .collect(),
    );
    let nested_literals = lease
        .activate_module_literal_image(
            &[dreamvm_term::ModuleLiteralInput::etf(&nested_literal)],
            dreamvm_term::ModuleLiteralActivationIdentity::new(
                NonZeroU64::new(2).unwrap(),
                NonZeroU64::MIN,
            ),
            |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let imported = dreamvm_term::ActivatedModuleLiteralSelection::prepare_same_vm_process_module_literal_batch_import(
        vec![nested_literals.select_role(&nested_literals.roles()[0]).unwrap()],
        &lease,
    ).unwrap();
    let mut nested_map = proof.nil();
    heap.with_term_scope(|mut scope| {
        let commit = scope
            .prepare_same_vm_module_literal_batch_install(&lease, imported, |_| {
                Ok::<_, Infallible>(dreamvm_gc::Rootset::with_capacity(0))
            })
            .unwrap()
            .install()
            .unwrap();
        commit
            .into_parts()
            .0
            .into_values()
            .next()
            .unwrap()
            .publish_into(&mut nested_map);
    });
    // Publish nested direct keys as actual resident overlays. Frozen
    // Store keys alone do not require a resident descendant admission.
    heap.with_term_scope(|mut scope| {
        for number in 40..42 {
            let plan = PreparedTermBuildPlan::build(0, |builder, _| {
                let number = builder.small(number)?;
                let inner = builder.tuple(&[number])?;
                let key = builder.tuple(&[inner])?;
                builder.select_result(key)
            })
            .unwrap();
            let built = scope
                .prepare_term_build(
                    &lease,
                    plan,
                    TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([])).unwrap(),
                    |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
                    |admission| {
                        admission.admit(nested_map).unwrap();
                        let mut roots = dreamvm_gc::Rootset::with_capacity(1);
                        roots.push(&mut nested_map);
                        Ok::<_, Infallible>(roots)
                    },
                )
                .unwrap()
                .build()
                .unwrap()
                .into_parts()
                .0;
            let mut key = scope.nil();
            built.publish_into(&mut key);
            let mut hash_roots = vec![key];
            let mut semantics = dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspace::new();
            let mut hash = None;
            for _ in 0..128 {
                use dreamvm_term::PreparedMapUpdateCandidateSemanticProgress as Progress;
                match scope
                    .start_or_resume_map_update_rooted_hash(
                        &lease,
                        3,
                        0,
                        dreamvm_term::PreparedMapUpdateResidentRootSet::new(&hash_roots, &[]),
                        &mut semantics,
                        &capability,
                        64,
                    )
                    .unwrap()
                {
                    Progress::Pending { .. } => {}
                    Progress::NeedHashCapacity { .. } => {
                        semantics.try_reserve_pending_hash_capacity().unwrap()
                    }
                    Progress::NeedBindingCapacity { .. } => {
                        semantics.try_reserve_pending_binding_capacity().unwrap()
                    }
                    Progress::NeedResidentIdentityCapacity { .. } => semantics
                        .try_reserve_pending_resident_identity_capacity()
                        .unwrap(),
                    Progress::NeedResidentSemanticRoot { need, .. } => {
                        let mut child = scope.nil();
                        scope
                            .fulfill_nonmoving_lexical_map_update_resident_semantic_root(
                                &lease,
                                &capability,
                                hash_roots[need.source_role()],
                                3,
                                need.source_role(),
                                &need,
                                &mut child,
                            )
                            .unwrap();
                        let role = hash_roots.len();
                        hash_roots.push(child);
                        semantics.bind_resident_semantic_root(&need, role).unwrap();
                    }
                    Progress::RetireDuplicateResidentRoot { duplicate_role, .. } => {
                        assert_eq!(duplicate_role + 1, hash_roots.len());
                        hash_roots.pop();
                    }
                    Progress::ReadyHash { hash: ready, .. } => {
                        hash = Some(ready);
                        break;
                    }
                    other => panic!("nested overlay key hash must remain bounded: {other:?}"),
                }
            }
            let mut value = proof.small(number).unwrap();
            let attempt = scope
                .try_install_nonmoving_map_update_point(
                    &lease,
                    3,
                    &mut nested_map,
                    key,
                    value,
                    hash.unwrap(),
                    dreamvm_term::PreparedMapUpdatePointRoute::Missing { insertion: 0 },
                    None,
                )
                .unwrap();
            let commit = match attempt {
                dreamvm_gc::ProcessRegionMapUpdatePointAttempt::Committed(commit) => commit,
                dreamvm_gc::ProcessRegionMapUpdatePointAttempt::NeedsInventory(pending) => {
                    scope
                        .install_prepared_map_update_point(&lease, pending, |admission| {
                            for word in [nested_map, key, value] {
                                admission.admit(word).unwrap();
                            }
                            let mut roots = dreamvm_gc::Rootset::with_capacity(3);
                            roots.push(&mut nested_map);
                            roots.push(&mut key);
                            roots.push(&mut value);
                            Ok::<_, Infallible>((roots, (), 0, 1, 2))
                        })
                        .unwrap()
                        .1
                }
            };
            assert!(commit.changed);
        }
    });
    *wrapper.roots.word_mut(root(2)).unwrap() = nested_map;
    wrapper.map_snapshots.slots[0].semantic_roots.clear();
    let mut nested_process =
        heap.with_term_scope(|scope| super::Process::new_in_term_scope(pid.clone(), scope));
    nested_process.yielding_bif = Some(wrapper);
    let snapshot = dreamvm_error::YieldingMapSnapshotId::from_resident_parts(
        NonZeroU64::new(7).unwrap(),
        0,
        NonZeroU64::new(3).unwrap(),
    );
    let mut fulfilled_nested_source = false;
    heap.with_term_scope(|mut scope| {
        for _ in 0..128 {
            use dreamvm_term::PreparedResidentMapSnapshotProgress as Progress;
            let progress = {
                let slot = &mut nested_process
                    .yielding_bif
                    .as_mut()
                    .unwrap()
                    .map_snapshots
                    .slots[0];
                scope
                    .start_or_resume_resident_map_snapshot(
                        &lease,
                        3,
                        &mut slot.semantics,
                        dreamvm_term::PreparedMapUpdateResidentRootSet::new(
                            &[nested_map],
                            &slot.semantic_roots,
                        ),
                        &capability,
                        0,
                        0,
                        dreamvm_term::RegionSetPersistentMapSnapshotDirection::Forward,
                        dreamvm_term::RegionSetPersistentMapSnapshotRole::Association,
                        slot.order,
                        64,
                    )
                    .unwrap()
            };
            match progress {
                Progress::Pending { .. } => {}
                Progress::NeedPairCapacity { .. } => nested_process
                    .reserve_resident_yielding_map_snapshot(
                        snapshot,
                        super::YieldingMapSnapshotReservation::Pair,
                    )
                    .unwrap(),
                Progress::NeedBindingCapacity { .. } => nested_process
                    .reserve_resident_yielding_map_snapshot(
                        snapshot,
                        super::YieldingMapSnapshotReservation::Binding,
                    )
                    .unwrap(),
                Progress::NeedResidentIdentityCapacity { .. } => nested_process
                    .reserve_resident_yielding_map_snapshot(
                        snapshot,
                        super::YieldingMapSnapshotReservation::ResidentIdentity,
                    )
                    .unwrap(),
                Progress::NeedScheduleCapacity { .. } => nested_process
                    .reserve_resident_yielding_map_snapshot(
                        snapshot,
                        super::YieldingMapSnapshotReservation::Schedule,
                    )
                    .unwrap(),
                Progress::NeedResidentSemanticRoot { need, .. } => {
                    let source_role = need.source_role();
                    let mut admission = nested_process
                        .prepare_resident_yielding_map_snapshot_semantic_root(snapshot, need)
                        .unwrap();
                    nested_process
                        .with_resident_yielding_map_snapshot_semantic_root_slots(
                            &mut admission,
                            |generation, role, need, source, target| {
                                assert_eq!(role, source_role);
                                scope.fulfill_nonmoving_lexical_map_update_resident_semantic_root(
                                    &lease,
                                    &capability,
                                    source,
                                    generation,
                                    role,
                                    need,
                                    target,
                                )
                            },
                        )
                        .unwrap()
                        .unwrap();
                    nested_process
                        .finish_resident_yielding_map_snapshot_semantic_root(admission)
                        .unwrap();
                    if source_role != 0 {
                        fulfilled_nested_source = true;
                        break;
                    }
                }
                other => panic!("nested keys must request a descendant: {other:?}"),
            }
        }
    });
    assert!(fulfilled_nested_source);
    wrapper = nested_process.yielding_bif.take().unwrap();
    wrapper.map_snapshots.slots[0].semantics.clear();
    wrapper.map_snapshots.slots[0].semantic_roots.clear();
    let mut map = proof.nil();
    heap.with_term_scope(|mut scope| {
        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let key = builder.small(31)?;
            let value = builder.small(47)?;
            let map = builder.singleton_map(key, value)?;
            builder.select_result(map)
        })
        .unwrap();
        scope
            .prepare_term_build(
                &lease,
                plan,
                TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
                |_| Ok::<_, Infallible>(dreamvm_gc::Rootset::with_capacity(0)),
            )
            .unwrap()
            .build()
            .unwrap()
            .into_parts()
            .0
            .publish_into(&mut map);
    });
    *wrapper.roots.word_mut(root(2)).unwrap() = map;
    wrapper.map_snapshots.slots[0].semantic_roots.clear();
    let mut process = heap.with_term_scope(|scope| super::Process::new_in_term_scope(pid, scope));
    heap.with_term_scope(|mut scope| {
        let slot = &mut wrapper.map_snapshots.slots[0];
        let mut roots = vec![map];
        let mut ready = None;
        for _ in 0..128 {
            use dreamvm_term::PreparedResidentMapSnapshotProgress as Progress;
            let progress = scope
                .start_or_resume_resident_map_snapshot(
                    &lease,
                    3,
                    &mut slot.semantics,
                    dreamvm_term::PreparedMapUpdateResidentRootSet::new(&roots, &[]),
                    &capability,
                    0,
                    0,
                    dreamvm_term::RegionSetPersistentMapSnapshotDirection::Forward,
                    dreamvm_term::RegionSetPersistentMapSnapshotRole::Association,
                    slot.order,
                    64,
                )
                .unwrap();
            match progress {
                Progress::Pending { .. } => {}
                Progress::NeedPairCapacity { .. } => {
                    slot.semantics.try_reserve_pending_pair_capacity().unwrap()
                }
                Progress::NeedBindingCapacity { .. } => slot
                    .semantics
                    .try_reserve_pending_binding_capacity()
                    .unwrap(),
                Progress::NeedResidentIdentityCapacity { .. } => slot
                    .semantics
                    .try_reserve_pending_resident_identity_capacity()
                    .unwrap(),
                Progress::NeedScheduleCapacity { .. } => slot
                    .semantics
                    .try_reserve_pending_hybrid_schedule_capacity()
                    .unwrap(),
                Progress::NeedResidentSemanticRoot { need, .. } => {
                    let mut child = scope.nil();
                    scope
                        .fulfill_nonmoving_map_update_resident_semantic_root(
                            &lease,
                            roots[need.source_role()],
                            3,
                            need.source_role(),
                            &need,
                            &mut child,
                        )
                        .unwrap();
                    let role = roots.len();
                    roots.push(child);
                    slot.semantics
                        .bind_resident_semantic_root(&need, role)
                        .unwrap();
                }
                Progress::Ready { entry, .. } => {
                    ready = Some(entry);
                    break;
                }
                other => panic!("one association must become ready: {other:?}"),
            }
        }
        let entry = ready.expect("one-pair snapshot remains bounded");
        slot.semantic_roots.extend_from_slice(&roots[1..]);
        slot.ready_entry = Some(entry);
        slot.ready_has_more = Some(false);
        process.yielding_bif = Some(wrapper);
        let snapshot = dreamvm_error::YieldingMapSnapshotId::from_resident_parts(
            NonZeroU64::new(7).unwrap(),
            0,
            NonZeroU64::new(3).unwrap(),
        );
        for (role, expected) in [
            (
                dreamvm_error::YieldingMapSnapshotRole::Association,
                vec![
                    proof.small(31).unwrap(),
                    proof.small(47).unwrap(),
                    proof.small(10).unwrap(),
                ],
            ),
            (
                dreamvm_error::YieldingMapSnapshotRole::Key,
                vec![proof.small(31).unwrap(), proof.small(10).unwrap()],
            ),
            (
                dreamvm_error::YieldingMapSnapshotRole::Value,
                vec![proof.small(47).unwrap(), proof.small(10).unwrap()],
            ),
        ] {
            let slot = &mut process.yielding_bif.as_mut().unwrap().map_snapshots.slots[0];
            slot.role = role;
            slot.semantic_root_admission = None;
            let mut prepared = process
                .prepare_resident_yielding_map_snapshot_step(snapshot, root(0))
                .unwrap();
            let pins = process
                .pin_resident_yielding_map_snapshot_inputs(&mut scope, &prepared)
                .unwrap();
            assert_eq!(pins.len(), expected.len());
            let mut fields = vec![scope.nil(); expected.len()];
            for (pin, field) in pins.into_iter().zip(&mut fields) {
                let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
                    let value = builder.existing(roots.get(0).expect("one exact pin root"))?;
                    builder.select_result(value)
                })
                .unwrap();
                let built = match scope
                    .try_term_tail_build(&lease, plan, vec![pin], |atom| {
                        Ok::<_, Infallible>(atom_registry::intern_atom(&atom))
                    })
                    .unwrap_or_else(|_| panic!("an exact immediate pin must qualify"))
                {
                    dreamvm_gc::ProcessRegionTermTailBuildAttempt::Appended(built) => built,
                    _ => panic!("an existing immediate root needs no capacity"),
                };
                built.publish_into(field);
            }
            assert_eq!(fields, expected);
            prepared.position += 1;
            assert!(matches!(
                process.pin_resident_yielding_map_snapshot_inputs(&mut scope, &prepared),
                Err(YieldingResumeFailure::InvalidRoot)
            ));
            prepared.position -= 1;
            let slot = &mut process.yielding_bif.as_mut().unwrap().map_snapshots.slots[0];
            slot.semantic_root_admission = Some(slot.semantic_roots.len());
            assert!(matches!(
                process.pin_resident_yielding_map_snapshot_inputs(&mut scope, &prepared),
                Err(YieldingResumeFailure::InvalidRoot)
            ));
            let slot = &process.yielding_bif.as_ref().unwrap().map_snapshots.slots[0];
            assert_eq!(slot.position, 0);
            assert_eq!(slot.checkpoint, prepared.checkpoint);
            assert_eq!(slot.ready_entry, Some(entry));
            assert_eq!(slot.ready_has_more, Some(false));
        }
    });
}
