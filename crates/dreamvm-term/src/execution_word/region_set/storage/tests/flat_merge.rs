//! Flat merge proof, original tuple identity and generation ownership.

use super::map_semantic::append_canonical_direct_map;
use super::*;

const GENERATION: u64 = 421;

fn qualification(domain: &Domain) -> crate::ActivatedModuleLiteralCohort {
    domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&EtfTerm::Nil)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap()
}

fn reserve(
    workspace: &mut PreparedMapUpdateCandidateSemanticWorkspace,
    progress: PreparedMapUpdateCandidateSemanticProgress,
    bank: &mut Vec<ExecutionWord>,
) {
    use PreparedMapUpdateCandidateSemanticProgress as P;
    match progress {
        P::Pending { .. } => {}
        P::NeedPairCapacity { .. } => workspace.try_reserve_pending_pair_capacity().unwrap(),
        P::NeedResidentIdentityCapacity { .. } => workspace
            .try_reserve_pending_resident_identity_capacity()
            .unwrap(),
        P::NeedMapScheduleCapacity { .. } => workspace
            .try_reserve_pending_map_schedule_capacity()
            .unwrap(),
        P::RetireDuplicateResidentRoot {
            duplicate_role,
            canonical_role,
            ..
        } => {
            assert_eq!(duplicate_role + 1, 2 + bank.len());
            assert!(canonical_role < duplicate_role);
            bank.pop();
        }
        other => panic!("unexpected Flat merge progress {other:?}"),
    }
}

fn finish(
    owner: &mut RegionSetOwner,
    domain: &Domain,
    capability: &ActivatedModuleLiteralSemanticCapability<'_>,
    maps: [ExecutionWord; 2],
    workspace: &mut PreparedMapUpdateCandidateSemanticWorkspace,
    bank: &mut Vec<ExecutionWord>,
    budget: usize,
) -> bool {
    for _ in 0..20_000 {
        match owner
            .advance_flat_map_merge_reuse(
                &domain.lease,
                GENERATION,
                workspace,
                maps,
                bank,
                capability,
                budget,
            )
            .unwrap()
        {
            RegionSetFlatMapMergeReuseStep::Pending(step) => {
                assert!(step.work <= budget);
                reserve(workspace, step.progress, bank);
            }
            RegionSetFlatMapMergeReuseStep::NotReusable => return false,
            RegionSetFlatMapMergeReuseStep::Reused => return true,
        }
    }
    panic!("Flat merge did not complete its bounded work")
}

fn collect(
    owner: &mut RegionSetOwner,
    domain: &Domain,
    maps: &mut [ExecutionWord; 2],
    bank: &mut Vec<ExecutionWord>,
    workspace: &mut PreparedMapUpdateCandidateSemanticWorkspace,
    kind: RegionSetCollectionKind,
) {
    workspace
        .validate_flat_map_merge_sources(*maps, bank)
        .unwrap();
    let mut inventory = maps.to_vec();
    inventory.extend_from_slice(bank);
    let end = inventory.len();
    let refresh = workspace
        .flat_map_merge_in_progress()
        .then(|| RegionSetFlatMergeCollectionRefresh::new(GENERATION, workspace, [0, 1], 2..end));
    owner
        .compact_stopped_roots_with_flat_merge_refresh(
            &domain.lease,
            kind,
            &mut inventory,
            None,
            &literal_area_scan::NoRetainedFragments,
            refresh,
            |_| true,
            |_| 0,
        )
        .unwrap()
        .unwrap();
    maps.copy_from_slice(&inventory[..2]);
    *bank = inventory[2..].to_vec();
}

fn prove_prefix(
    owner: &mut RegionSetOwner,
    domain: &Domain,
    capability: &crate::ActivatedModuleLiteralSemanticCapability<'_>,
    maps: [ExecutionWord; 2],
    workspace: &mut PreparedMapUpdateCandidateSemanticWorkspace,
    bank: &mut Vec<ExecutionWord>,
    count: usize,
) {
    for _ in 0..20_000 {
        let RegionSetFlatMapMergeReuseStep::Pending(step) = owner
            .advance_flat_map_merge_reuse(
                &domain.lease,
                GENERATION,
                workspace,
                maps,
                bank,
                capability,
                1,
            )
            .unwrap()
        else {
            panic!("pause at completed subset prefix")
        };
        reserve(workspace, step.progress, bank);
        if workspace.flat_merge.as_ref().unwrap().next_key == count {
            return;
        }
    }
    panic!("bounded prefix did not complete")
}

fn refuse_collection(
    owner: &mut RegionSetOwner,
    domain: &Domain,
    maps: [ExecutionWord; 2],
    bank: &[ExecutionWord],
    workspace: &mut PreparedMapUpdateCandidateSemanticWorkspace,
) {
    let mut inventory = maps.to_vec();
    inventory.extend_from_slice(bank);
    let original = inventory.clone();
    let before = owner_projection_state(owner);
    let prefix = workspace.flat_merge.as_ref().unwrap().next_key;
    let roles = workspace.resident_roles.clone();
    let end = inventory.len();
    let refresh = RegionSetFlatMergeCollectionRefresh::new(GENERATION, workspace, [0, 1], 2..end);
    assert!(
        owner
            .compact_stopped_roots_with_flat_merge_refresh_inner(
                &domain.lease,
                RegionSetCollectionKind::Full,
                &mut inventory,
                None,
                &literal_area_scan::NoRetainedFragments,
                Some(refresh),
                |_| true,
                |_| 0,
                RelocationFaultSelector::selected(RelocationFaultPoint::BeforeSwap),
            )
            .is_err()
    );
    assert_eq!(inventory, original);
    assert_eq!(owner_projection_state(owner), before);
    assert_eq!(workspace.flat_merge.as_ref().unwrap().next_key, prefix);
    assert_eq!(workspace.resident_roles, roles);
}

#[test]
fn flat_merge_raw_refresh_restarts_proof_even_after_unrelated_gc() {
    for after_gc in [false, true] {
        for lexical in [false, true] {
            let domain = Domain::new();
            let literal_terms = [1, 2].map(|key| {
                EtfTerm::Map(vec![(
                    EtfTerm::SmallInteger(key),
                    EtfTerm::SmallInteger(10),
                )])
            });
            let literals = literal_terms.each_ref().map(ModuleLiteralInput::etf);
            let cohort = domain
                .lease
                .activate_module_literal_image(
                    &literals,
                    module_literal_activation_identity(),
                    |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
                )
                .unwrap();
            cohort
                .resident_literal_area()
                .unwrap()
                .enable_admission()
                .unwrap();
            let capability = cohort.lexical_semantic_capability();
            let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
            let mut roots = Vec::new();
            append_canonical_direct_map(&mut owner, &domain, &mut roots, &[(1, 11)]);
            append_canonical_direct_map(&mut owner, &domain, &mut roots, &[(3, 33)]);
            let imported = owner
                .install_prepared_same_vm_module_literal_batch(
                    &domain.lease,
                    roots.clone().into_boxed_slice(),
                    prepare_module_literal_batch(&cohort, &[0, 1], &domain.lease),
                    RegionSetFragmentInstallVHeapBase::default(),
                )
                .unwrap();
            if let Some(rewritten) = imported.rewritten_existing_roots {
                roots = rewritten.into_vec();
            }
            roots.extend(imported.exported_roots.iter().copied());
            let mut bank = Vec::new();
            let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
            prove_prefix(
                &mut owner,
                &domain,
                &capability,
                [roots[2], roots[0]],
                &mut workspace,
                &mut bank,
                1,
            );
            assert!(
                workspace.semantic.is_clear(),
                "inner comparator is complete"
            );
            assert!(workspace.flat_merge.is_some());
            if after_gc {
                // This real collection moves all maps, but supplies no scoped
                // merge loan. An arbitrary refresh still cannot keep proof.
                owner
                    .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Full, &mut roots)
                    .unwrap();
            }
            let maps = [roots[3], roots[1]];
            let original_keys = owner
                .map_update_direct_flat_shape(maps[1])
                .unwrap()
                .unwrap()
                .keys_tuple;
            let left_keys = owner
                .map_update_direct_flat_shape(maps[0])
                .unwrap()
                .unwrap()
                .keys_tuple;
            let supplied = [left_keys, original_keys, ExecutionWord::nil()];
            let before = owner_projection_state(&owner);
            let mut forged = maps.to_vec();
            forged.extend_from_slice(&supplied);
            let original_forged = forged.clone();
            let end = forged.len();
            assert!(
                owner
                    .compact_stopped_roots_with_flat_merge_refresh(
                        &domain.lease,
                        RegionSetCollectionKind::Full,
                        &mut forged,
                        None,
                        &literal_area_scan::NoRetainedFragments,
                        Some(RegionSetFlatMergeCollectionRefresh::new(
                            GENERATION,
                            &mut workspace,
                            [0, 1],
                            2..end
                        )),
                        |_| true,
                        |_| 0,
                    )
                    .is_err(),
                "a constructed scoped request grants no source substitution authority"
            );
            assert_eq!(forged, original_forged);
            assert_eq!(workspace.flat_merge.as_ref().unwrap().next_key, 1);
            assert_eq!(owner_projection_state(&owner), before);
            if lexical {
                owner
                    .refresh_lexical_map_update_candidate_semantics_after_collection(
                        &domain.lease,
                        &capability,
                        GENERATION,
                        &mut workspace,
                        &maps,
                        &supplied,
                    )
                    .unwrap();
            } else {
                owner
                    .refresh_map_update_candidate_semantics_after_collection(
                        &domain.lease,
                        GENERATION,
                        &mut workspace,
                        &maps,
                        &supplied,
                    )
                    .unwrap();
            }
            assert!(!workspace.flat_map_merge_in_progress());
            assert_eq!(owner_projection_state(&owner), before);
            bank = supplied.to_vec();
            assert!(!finish(
                &mut owner,
                &domain,
                &capability,
                maps,
                &mut workspace,
                &mut bank,
                1
            ));
            assert_eq!(owner_projection_state(&owner), before);
            assert_eq!(
                owner
                    .map_update_direct_flat_shape(maps[1])
                    .unwrap()
                    .unwrap()
                    .keys_tuple,
                original_keys
            );
            owner.close();
        }
    }
}

#[test]
fn flat_merge_reuses_strict_subset_and_refuses_missing_key() {
    for (left, reused) in [(vec![(1, 10)], true), (vec![(3, 30)], false)] {
        let domain = Domain::new();
        let cohort = qualification(&domain);
        let capability = cohort.lexical_semantic_capability();
        let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let mut roots = Vec::new();
        append_canonical_direct_map(&mut owner, &domain, &mut roots, &left);
        append_canonical_direct_map(&mut owner, &domain, &mut roots, &[(1, 99), (2, 88)]);
        let maps = [roots[0], roots[1]];
        let old_keys = owner
            .map_update_direct_flat_shape(maps[1])
            .unwrap()
            .unwrap()
            .keys_tuple;
        let stock = owner.heap_word_observation();
        let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
        let mut bank = Vec::new();
        assert_eq!(
            finish(
                &mut owner,
                &domain,
                &capability,
                maps,
                &mut workspace,
                &mut bank,
                1
            ),
            reused
        );
        assert_eq!(
            owner
                .map_update_direct_flat_shape(maps[1])
                .unwrap()
                .unwrap()
                .keys_tuple,
            old_keys
        );
        assert_eq!(owner.heap_word_observation(), stock);
        assert!(workspace.is_clear());
        owner.close();
    }
}

#[test]
fn flat_merge_rejects_substituted_sources_and_unrelated_workspace() {
    let domain = Domain::new();
    let cohort = qualification(&domain);
    let capability = cohort.lexical_semantic_capability();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let mut roots = Vec::new();
    for pairs in [&[(1, 1)][..], &[(1, 2)][..], &[(2, 3)][..]] {
        append_canonical_direct_map(&mut owner, &domain, &mut roots, pairs);
    }
    let maps = [roots[0], roots[1]];
    let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
    let mut bank = Vec::new();
    assert!(matches!(
        owner
            .advance_flat_map_merge_reuse(
                &domain.lease,
                GENERATION,
                &mut workspace,
                maps,
                &mut bank,
                &capability,
                1
            )
            .unwrap(),
        RegionSetFlatMapMergeReuseStep::Pending(_)
    ));
    assert!(
        workspace
            .validate_flat_map_merge_sources([roots[0], roots[2]], &bank)
            .is_err()
    );
    let result = owner.with_yielding_semantic_pair_loan(|loan| {
        loan.advance_lexical_with_resident_root_bank(
            &domain.lease,
            GENERATION,
            &mut workspace,
            maps,
            &mut bank,
            &capability,
            PreparedLexicalSemanticPurpose::ExactEquality,
            PreparedLexicalSemanticOperandRef::Resident(maps[0]),
            Some(0),
            None,
            PreparedLexicalSemanticOperandRef::Resident(maps[0]),
            Some(0),
            None,
            64,
            |_| true,
        )
    });
    assert!(
        result.is_err(),
        "a generic true comparison cannot replace merge proof"
    );
    assert!(
        owner
            .advance_flat_map_merge_reuse(
                &domain.lease,
                GENERATION,
                &mut workspace,
                [roots[0], roots[2]],
                &mut bank,
                &capability,
                1
            )
            .is_err()
    );
    assert_eq!(
        owner
            .map_update_direct_flat_shape(roots[1])
            .unwrap()
            .unwrap()
            .pair_count,
        1
    );
    owner.close();
}

#[test]
fn flat_merge_coages_same_literal_binding_and_keeps_abandoned_keys_occupied() {
    for minors in 0..=2 {
        let domain = Domain::new();
        let literal = EtfTerm::Map(vec![
            (EtfTerm::SmallInteger(1), EtfTerm::SmallInteger(10)),
            (EtfTerm::SmallInteger(2), EtfTerm::SmallInteger(20)),
        ]);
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
        let capability = cohort.lexical_semantic_capability();
        let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let mut roots = Vec::new();
        append_canonical_direct_map(&mut owner, &domain, &mut roots, &[(1, 99), (2, 88)]);
        for _ in 0..minors {
            owner
                .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Minor, &mut roots)
                .unwrap();
        }
        let imported = owner
            .install_prepared_same_vm_module_literal_batch(
                &domain.lease,
                roots.clone().into_boxed_slice(),
                prepare_module_literal_batch(&cohort, &[0], &domain.lease),
                RegionSetFragmentInstallVHeapBase::default(),
            )
            .unwrap();
        if let Some(rewritten) = imported.rewritten_existing_roots {
            roots = rewritten.into_vec();
        }
        let mut maps = [imported.exported_roots[0], roots[0]];
        let original_right = maps[1];
        let original_keys = owner
            .map_update_direct_flat_shape(maps[1])
            .unwrap()
            .unwrap()
            .keys_tuple;
        let literal_keys = owner
            .map_update_direct_flat_shape(maps[0])
            .unwrap()
            .unwrap()
            .keys_tuple;
        let DecodedExecutionWord::External(binding_word) = literal_keys.decode().unwrap() else {
            panic!("literal keys retain the Area binding")
        };
        let binding_index = binding_word.owner_slot() as usize - 1;
        let generation = owner.core.as_ref().unwrap().cold[binding_index].generation;
        let stock = owner.heap_word_observation();
        let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
        let mut bank = Vec::new();
        assert!(finish(
            &mut owner,
            &domain,
            &capability,
            maps,
            &mut workspace,
            &mut bank,
            1
        ));
        assert_eq!(maps[1], original_right);
        assert_eq!(
            owner
                .map_update_direct_flat_shape(maps[1])
                .unwrap()
                .unwrap()
                .keys_tuple,
            literal_keys
        );
        assert_ne!(literal_keys, original_keys);
        assert_eq!(
            owner.core.as_ref().unwrap().cold[binding_index].generation,
            generation
        );
        let age = owner.core.as_ref().unwrap().cold[binding_index].age;
        assert_eq!(
            age,
            match minors {
                0 => HeapObjectAge::Fresh,
                1 => HeapObjectAge::Survivor,
                _ => HeapObjectAge::Old,
            }
        );
        assert_eq!(owner.heap_word_observation(), stock);
        assert!(
            owner
                .with_owner_term_ref(original_keys, |keys| keys.tuple_arity().unwrap())
                .is_ok(),
            "abandoned keys remain occupied"
        );
        bank.clear();
        for _ in 0..3 {
            collect(
                &mut owner,
                &domain,
                &mut maps,
                &mut bank,
                &mut workspace,
                RegionSetCollectionKind::Minor,
            );
        }
        owner.close();
    }
}

#[test]
fn flat_merge_gc_preserves_completed_subset_prefix() {
    let domain = Domain::new();
    let cohort = qualification(&domain);
    let capability = cohort.lexical_semantic_capability();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let mut roots = Vec::new();
    append_canonical_direct_map(&mut owner, &domain, &mut roots, &[(1, 1), (2, 2), (3, 3)]);
    append_canonical_direct_map(
        &mut owner,
        &domain,
        &mut roots,
        &[(1, 11), (2, 22), (3, 33), (4, 44)],
    );
    let mut maps = [roots[0], roots[1]];
    let mut bank = Vec::new();
    let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
    loop {
        let RegionSetFlatMapMergeReuseStep::Pending(step) = owner
            .advance_flat_map_merge_reuse(
                &domain.lease,
                GENERATION,
                &mut workspace,
                maps,
                &mut bank,
                &capability,
                1,
            )
            .unwrap()
        else {
            panic!("pause after first key")
        };
        reserve(&mut workspace, step.progress, &mut bank);
        if workspace.flat_merge.as_ref().unwrap().next_key == 1 {
            break;
        }
    }
    // Signal-fold construction can interrupt a yielded merge. Both its
    // moving replacement and subsequent tail append preserve this prefix.
    for fields in [2048, 1] {
        let mut inventory = maps.to_vec();
        inventory.extend_from_slice(&bank);
        let end = inventory.len();
        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let value = builder.small(42)?;
            let tuple = builder.tuple(&vec![value; fields])?;
            builder.select_result(tuple)
        })
        .unwrap()
        .prepare_same_vm_process_term_build(
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            TermBuildRootMap::from_complete_inventory_ordinals(end, Box::new([])).unwrap(),
        )
        .unwrap();
        let commit = owner
            .install_prepared_term_build_with_flat_merge_refresh(
                &domain.lease,
                inventory.clone().into_boxed_slice(),
                RegionSetFragmentInstallVHeapBase::default(),
                plan,
                Some(RegionSetFlatMergeCollectionRefresh::new(
                    GENERATION,
                    &mut workspace,
                    [0, 1],
                    2..end,
                )),
            )
            .unwrap();
        if fields == 2048 {
            assert!(
                commit.rewritten_existing_roots.is_some(),
                "actual moving build"
            );
        }
        if let Some(rewritten) = commit.rewritten_existing_roots {
            inventory = rewritten.into_vec();
        }
        assert_eq!(workspace.flat_merge.as_ref().unwrap().next_key, 1);
        maps.copy_from_slice(&inventory[..2]);
        bank = inventory[2..end].to_vec();
    }
    // The actual mailbox entrypoints carry reservation and ref-event hooks.
    // They preserve this same prefix through repeated moving publications.
    let reference = domain.vm.mint_ref_words(&[101, 103, 107]).unwrap();
    #[derive(Clone, Copy)]
    enum IncomingBuild {
        Message,
        Pair,
        DeferredPayload,
    }
    for mode in [
        IncomingBuild::Message,
        IncomingBuild::Pair,
        IncomingBuild::DeferredPayload,
    ] {
        let mut inventory = maps.to_vec();
        inventory.extend_from_slice(&bank);
        let end = inventory.len();
        let fields = LiveB5Source::open(&owner)
            .unwrap()
            .descriptor
            .young_capacity
            + 1;
        let prepare = || {
            let plan = PreparedTermBuildPlan::build(0, |builder, _| {
                let reference = builder.reference(reference.clone())?;
                let mut values = vec![reference; fields];
                let scalar = builder.small(42)?;
                values[fields - 1] = scalar;
                let payload = builder.tuple(&values)?;
                let root = if matches!(mode, IncomingBuild::Message) {
                    payload
                } else {
                    builder.tuple(&[payload, scalar])?
                };
                builder.select_result(root)
            })
            .unwrap()
            .prepare_same_vm_process_term_build(
                |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                TermBuildRootMap::from_complete_inventory_ordinals(end, Box::new([])).unwrap(),
            )
            .unwrap();
            if !matches!(mode, IncomingBuild::DeferredPayload) {
                plan.with_incoming_message_allocation(None)
            } else {
                plan
            }
        };
        if matches!(mode, IncomingBuild::Message) {
            let before = owner_projection_state(&owner);
            let failed = owner.install_prepared_message_term_build(
                &domain.lease,
                inventory.clone().into_boxed_slice(),
                RegionSetFragmentInstallVHeapBase::default(),
                prepare(),
                &mut || Err(RegionSetTermBuildRejection::Allocation),
                None,
                Some(RegionSetFlatMergeCollectionRefresh::new(
                    GENERATION,
                    &mut workspace,
                    [0, 1],
                    2..end,
                )),
            );
            assert!(failed.is_err());
            assert_eq!(owner_projection_state(&owner), before);
            assert_eq!(workspace.flat_merge.as_ref().unwrap().next_key, 1);
        }
        let backing = b5_families::physical_identity(&owner).0;
        let mut references = Vec::new();
        let mut events = |reference| references.push(reference);
        let mut reserve = || Ok(());
        let refresh = Some(RegionSetFlatMergeCollectionRefresh::new(
            GENERATION,
            &mut workspace,
            [0, 1],
            2..end,
        ));
        let commit = match mode {
            IncomingBuild::Message => owner.install_prepared_message_term_build(
                &domain.lease,
                inventory.into_boxed_slice(),
                RegionSetFragmentInstallVHeapBase::default(),
                prepare(),
                &mut reserve,
                Some(&mut events),
                refresh,
            ),
            IncomingBuild::Pair => owner.install_prepared_message_pair_term_build(
                &domain.lease,
                inventory.into_boxed_slice(),
                RegionSetFragmentInstallVHeapBase::default(),
                prepare(),
                &mut reserve,
                Some(&mut events),
                refresh,
            ),
            IncomingBuild::DeferredPayload => owner.install_prepared_tuple_payload_ref_term_build(
                &domain.lease,
                inventory.into_boxed_slice(),
                RegionSetFragmentInstallVHeapBase::default(),
                prepare(),
                &mut events,
                refresh,
            ),
        }
        .unwrap();
        assert_ne!(
            backing,
            b5_families::physical_identity(&owner).0,
            "mailbox build must actually move"
        );
        assert_eq!(references, [[101, 103, 107]]);
        let rewritten = commit.rewritten_existing_roots.unwrap();
        maps.copy_from_slice(&rewritten[..2]);
        bank = rewritten[2..end].to_vec();
        assert_eq!(workspace.flat_merge.as_ref().unwrap().next_key, 1);
    }
    let fragment_domain = HamtFragmentDomain::new(&domain.vm);
    for events_enabled in [false, true] {
        let mut inventory = maps.to_vec();
        inventory.extend_from_slice(&bank);
        let end = inventory.len();
        let fields = LiveB5Source::open(&owner)
            .unwrap()
            .descriptor
            .young_capacity
            + 1;
        let owned = fragment_domain
            .sealed_tuple(&vec![42; fields])
            .0
            .into_owned_roots()
            .unwrap()
            .into_terms()
            .collect::<Vec<_>>();
        let prepare = || {
            OwnedTerm::prepare_same_vm_process_import_batch_borrowed(
                &owned,
                |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            )
            .unwrap()
            .with_incoming_message_allocation(None)
        };
        let before = owner_projection_state(&owner);
        let failed = owner
            .install_prepared_same_vm_owned_term_import_batch_with_fragment_slot_and_ref_events(
                &domain.lease,
                inventory.clone().into_boxed_slice(),
                prepare(),
                RegionSetFragmentInstallVHeapBase::default(),
                || Err(RegionSetTermBuildRejection::Allocation),
                None,
                Some(RegionSetFlatMergeCollectionRefresh::new(
                    GENERATION,
                    &mut workspace,
                    [0, 1],
                    2..end,
                )),
            );
        assert!(failed.is_err());
        assert_eq!(owner_projection_state(&owner), before);
        assert_eq!(workspace.flat_merge.as_ref().unwrap().next_key, 1);
        let backing = b5_families::physical_identity(&owner).0;
        let mut events = |_| {};
        let commit = owner
            .install_prepared_same_vm_owned_term_import_batch_with_fragment_slot_and_ref_events(
                &domain.lease,
                inventory.into_boxed_slice(),
                prepare(),
                RegionSetFragmentInstallVHeapBase::default(),
                || Ok(()),
                events_enabled.then_some(&mut events as &mut dyn FnMut([u32; 3])),
                Some(RegionSetFlatMergeCollectionRefresh::new(
                    GENERATION,
                    &mut workspace,
                    [0, 1],
                    2..end,
                )),
            )
            .unwrap();
        assert_ne!(
            backing,
            b5_families::physical_identity(&owner).0,
            "owned mailbox import must actually move"
        );
        let rewritten = commit.rewritten_existing_roots.unwrap();
        maps.copy_from_slice(&rewritten[..2]);
        bank = rewritten[2..end].to_vec();
        assert_eq!(workspace.flat_merge.as_ref().unwrap().next_key, 1);
    }
    // Mixed owned payload recipes use the shared fused import/build owner.
    let mut inventory = maps.to_vec();
    inventory.extend_from_slice(&bank);
    let end = inventory.len();
    let fields = LiveB5Source::open(&owner)
        .unwrap()
        .descriptor
        .young_capacity
        + 1;
    let owned = fragment_domain
        .sealed_tuple(&vec![42; fields])
        .0
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .collect::<Vec<_>>();
    let prepare = || {
        PreparedTermBuildPlan::build(1, |builder, roots| {
            let payload = builder.existing(roots.get(0).unwrap())?;
            let root = builder.tuple(&[payload])?;
            builder.select_result(root)
        })
        .unwrap()
        .prepare_same_vm_owned_term_term_build(
            owned.clone(),
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        )
        .unwrap()
        .with_incoming_message_allocation(None)
    };
    let before = owner_projection_state(&owner);
    let failed = owner.install_prepared_message_owned_term_term_build(
        &domain.lease,
        inventory.clone().into_boxed_slice(),
        prepare(),
        RegionSetFragmentInstallVHeapBase::default(),
        &mut || Err(RegionSetTermBuildRejection::Allocation),
        None,
        Some(RegionSetFlatMergeCollectionRefresh::new(
            GENERATION,
            &mut workspace,
            [0, 1],
            2..end,
        )),
    );
    assert!(failed.is_err());
    assert_eq!(owner_projection_state(&owner), before);
    assert_eq!(workspace.flat_merge.as_ref().unwrap().next_key, 1);
    let backing = b5_families::physical_identity(&owner).0;
    let commit = owner
        .install_prepared_message_owned_term_term_build(
            &domain.lease,
            inventory.into_boxed_slice(),
            prepare(),
            RegionSetFragmentInstallVHeapBase::default(),
            &mut || Ok(()),
            Some(&mut |_| {}),
            Some(RegionSetFlatMergeCollectionRefresh::new(
                GENERATION,
                &mut workspace,
                [0, 1],
                2..end,
            )),
        )
        .unwrap();
    assert_ne!(
        backing,
        b5_families::physical_identity(&owner).0,
        "fused mailbox recipe must actually move"
    );
    maps.copy_from_slice(&commit.rewritten_existing_roots[..2]);
    bank = commit.rewritten_existing_roots[2..end].to_vec();
    assert_eq!(workspace.flat_merge.as_ref().unwrap().next_key, 1);
    refuse_collection(&mut owner, &domain, maps, &bank, &mut workspace);
    for kind in [
        RegionSetCollectionKind::Minor,
        RegionSetCollectionKind::Full,
        RegionSetCollectionKind::Hibernate,
        RegionSetCollectionKind::Minor,
    ] {
        collect(
            &mut owner,
            &domain,
            &mut maps,
            &mut bank,
            &mut workspace,
            kind,
        );
        assert_eq!(workspace.flat_merge.as_ref().unwrap().next_key, 1);
    }
    let mut inventory = maps.to_vec();
    inventory.extend_from_slice(&bank);
    let end = inventory.len();
    let deferred = owner
        .compact_stopped_roots_with_flat_merge_refresh(
            &domain.lease,
            RegionSetCollectionKind::Full,
            &mut inventory,
            None,
            &literal_area_scan::NoRetainedFragments,
            Some(RegionSetFlatMergeCollectionRefresh::new(
                GENERATION,
                &mut workspace,
                [0, 1],
                2..end,
            )),
            |_| false,
            |_| unreachable!("deferred collection has no geometry"),
        )
        .unwrap()
        .unwrap_err();
    assert_eq!(workspace.flat_merge.as_ref().unwrap().next_key, 1);
    owner
        .resume_deferred_collection_with_flat_merge_refresh(
            &domain.lease,
            &mut inventory,
            deferred,
            &literal_area_scan::NoRetainedFragments,
            Some(RegionSetFlatMergeCollectionRefresh::new(
                GENERATION,
                &mut workspace,
                [0, 1],
                2..end,
            )),
            |_| 0,
        )
        .unwrap();
    assert_eq!(workspace.flat_merge.as_ref().unwrap().next_key, 1);
    maps.copy_from_slice(&inventory[..2]);
    bank = inventory[2..].to_vec();
    assert!(finish(
        &mut owner,
        &domain,
        &capability,
        maps,
        &mut workspace,
        &mut bank,
        1
    ));
    owner.close();
}

#[test]
fn flat_merge_independent_workspaces_resume_after_young_index_reorder() {
    let domain = Domain::new();
    let activate = |key| {
        domain
            .lease
            .activate_module_literal_image(
                &[ModuleLiteralInput::etf(&EtfTerm::Map(vec![(
                    EtfTerm::SmallInteger(key),
                    EtfTerm::SmallInteger(10),
                )]))],
                module_literal_activation_identity(),
                |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
            )
            .unwrap()
    };
    let cohorts = [activate(1), activate(2)];
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let mut roots = Vec::new();
    append_canonical_direct_map(&mut owner, &domain, &mut roots, &[(1, 11)]);
    append_canonical_direct_map(&mut owner, &domain, &mut roots, &[(2, 22)]);
    for _ in 0..2 {
        owner
            .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Minor, &mut roots)
            .unwrap();
    }
    for cohort in &cohorts {
        cohort
            .resident_literal_area()
            .unwrap()
            .enable_admission()
            .unwrap();
        let installed = owner
            .install_prepared_same_vm_module_literal_batch(
                &domain.lease,
                roots.clone().into_boxed_slice(),
                prepare_module_literal_batch(cohort, &[0], &domain.lease),
                RegionSetFragmentInstallVHeapBase::default(),
            )
            .unwrap();
        if let Some(rewritten) = installed.rewritten_existing_roots {
            roots = rewritten.into_vec();
        }
        roots.push(installed.exported_roots[0]);
    }
    let first_maps = [roots[2], roots[0]];
    let second_maps = [roots[3], roots[1]];
    let first_capability = cohorts[0].lexical_semantic_capability();
    let second_capability = cohorts[1].lexical_semantic_capability();
    let mut first = PreparedMapUpdateCandidateSemanticWorkspace::new();
    let mut second = PreparedMapUpdateCandidateSemanticWorkspace::new();
    let mut first_bank = Vec::new();
    let mut second_bank = Vec::new();
    prove_prefix(
        &mut owner,
        &domain,
        &first_capability,
        first_maps,
        &mut first,
        &mut first_bank,
        1,
    );
    prove_prefix(
        &mut owner,
        &domain,
        &second_capability,
        second_maps,
        &mut second,
        &mut second_bank,
        1,
    );
    let original_order = owner.core.as_ref().unwrap().young_cold_slots.to_vec();
    assert_eq!(original_order.len(), 2);
    assert!(matches!(
        owner
            .advance_flat_map_merge_reuse(
                &domain.lease,
                GENERATION,
                &mut second,
                second_maps,
                &mut second_bank,
                &second_capability,
                1,
            )
            .unwrap(),
        RegionSetFlatMapMergeReuseStep::Pending(_)
    ));
    assert_eq!(second.flat_merge.as_ref().unwrap().young_index_cursor, 1);
    assert_eq!(second.flat_merge.as_ref().unwrap().next_key, 1);
    assert!(second.semantic.is_clear());
    let layout_generation = owner.core.as_ref().unwrap().layout_generation;
    let order_revision = owner.core.as_ref().unwrap().young_cold_order_revision;
    owner.core.as_deref_mut().unwrap().young_cold_order_revision = u64::MAX;
    let before = owner_projection_state(&owner);
    assert!(matches!(
        owner.advance_flat_map_merge_reuse(
            &domain.lease,
            GENERATION,
            &mut first,
            first_maps,
            &mut first_bank,
            &first_capability,
            1,
        ),
        Err(PreparedMapUpdateCandidateSemanticRootBankFailure::Plan(
            PreparedMapUpdateSemanticPlanRejection::Candidate
        ))
    ));
    assert_eq!(owner_projection_state(&owner), before);
    assert_eq!(
        owner.core.as_ref().unwrap().young_cold_slots.as_slice(),
        original_order.as_slice()
    );
    assert_eq!(
        owner.core.as_ref().unwrap().young_cold_order_revision,
        u64::MAX
    );
    owner.core.as_deref_mut().unwrap().young_cold_order_revision = order_revision;
    prove_prefix(
        &mut owner,
        &domain,
        &first_capability,
        first_maps,
        &mut first,
        &mut first_bank,
        1,
    );
    assert!(finish(
        &mut owner,
        &domain,
        &first_capability,
        first_maps,
        &mut first,
        &mut first_bank,
        1,
    ));
    let core = owner.core.as_ref().unwrap();
    assert_eq!(&core.young_cold_slots[..], &original_order[1..]);
    assert_eq!(core.layout_generation, layout_generation);
    assert_eq!(core.young_cold_order_revision, order_revision + 1);
    assert_eq!(second.flat_merge.as_ref().unwrap().next_key, 1);
    // Both proofs are already complete. This single work unit must find the
    // moved binding and commit; restarting the comparison cannot finish here.
    assert!(matches!(
        owner
            .advance_flat_map_merge_reuse(
                &domain.lease,
                GENERATION,
                &mut second,
                second_maps,
                &mut second_bank,
                &second_capability,
                1,
            )
            .unwrap(),
        RegionSetFlatMapMergeReuseStep::Reused
    ));
    for (maps, bank) in [(first_maps, first_bank), (second_maps, second_bank)] {
        assert_eq!(
            owner
                .map_update_direct_flat_shape(maps[1])
                .unwrap()
                .unwrap()
                .keys_tuple,
            bank[0],
        );
    }
    // Removing the final entry changes no survivor's position.
    assert_eq!(
        owner.core.as_ref().unwrap().young_cold_order_revision,
        order_revision + 1
    );
    owner.close();
}

#[test]
fn flat_merge_young_scan_keeps_progress_through_ingress_and_resets_at_gc() {
    let domain = Domain::new();
    let literal = |key| {
        EtfTerm::Map(vec![(
            EtfTerm::SmallInteger(key),
            EtfTerm::SmallInteger(10),
        )])
    };
    let activate = |key| {
        domain
            .lease
            .activate_module_literal_image(
                &[ModuleLiteralInput::etf(&literal(key))],
                module_literal_activation_identity(),
                |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
            )
            .unwrap()
    };
    let first = activate(1);
    let second = activate(2);
    for cohort in [&first, &second] {
        cohort
            .resident_literal_area()
            .unwrap()
            .enable_admission()
            .unwrap();
    }
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let mut roots = Vec::new();
    append_canonical_direct_map(&mut owner, &domain, &mut roots, &[(1, 11)]);
    append_canonical_direct_map(&mut owner, &domain, &mut roots, &[(2, 22)]);
    for _ in 0..2 {
        owner
            .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Minor, &mut roots)
            .unwrap();
    }
    let installed = owner
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            roots.clone().into_boxed_slice(),
            prepare_module_literal_batch(&first, &[0], &domain.lease),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    if let Some(rewritten) = installed.rewritten_existing_roots {
        roots = rewritten.into_vec();
    }
    roots.push(installed.exported_roots[0]);
    let references = (0..200)
        .map(|index| {
            Ref::external(
                erly_symbols::Ref::new(
                    Atom::known("young-scan@identity.test"),
                    0,
                    &[index + 1000, 1, 1],
                )
                .unwrap(),
            )
        })
        .collect::<Vec<_>>();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let mut fields = Vec::new();
        for reference in &references {
            fields.push(builder.reference(reference.clone())?);
        }
        let root = builder.tuple(&fields)?;
        builder.select_result(root)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(roots.len(), Box::new([])).unwrap(),
    )
    .unwrap();
    let installed = owner
        .install_prepared_term_build(
            &domain.lease,
            roots.clone().into_boxed_slice(),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap();
    if let Some(rewritten) = installed.rewritten_existing_roots {
        roots = rewritten.into_vec();
    }
    roots.push(installed.exported_root);
    // Real promotion removes the first Area from Young by swap removal,
    // leaving a valid order that differs from the cold directory order.
    assert!(finish(
        &mut owner,
        &domain,
        &first.lexical_semantic_capability(),
        [roots[2], roots[0]],
        &mut PreparedMapUpdateCandidateSemanticWorkspace::new(),
        &mut Vec::new(),
        4
    ));
    let young_order = owner.core.as_ref().unwrap().young_cold_slots.to_vec();
    assert!(young_order[0] > young_order[1]);
    let installed = owner
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            roots.clone().into_boxed_slice(),
            prepare_module_literal_batch(&second, &[0], &domain.lease),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    if let Some(rewritten) = installed.rewritten_existing_roots {
        roots = rewritten.into_vec();
    }
    assert_eq!(
        &owner.core.as_ref().unwrap().young_cold_slots[..young_order.len()],
        young_order.as_slice()
    );
    let mut maps = [installed.exported_roots[0], roots[1]];
    let capability = second.lexical_semantic_capability();
    let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
    let mut bank = Vec::new();
    prove_prefix(
        &mut owner,
        &domain,
        &capability,
        maps,
        &mut workspace,
        &mut bank,
        1,
    );
    let scan = owner
        .advance_flat_map_merge_reuse(
            &domain.lease,
            GENERATION,
            &mut workspace,
            maps,
            &mut bank,
            &capability,
            4,
        )
        .unwrap();
    assert!(matches!(scan, RegionSetFlatMapMergeReuseStep::Pending(_)));
    assert_eq!(workspace.flat_merge.as_ref().unwrap().young_index_cursor, 4);
    let mut extra_roots = vec![roots[0], roots[2], roots[3]];
    for moving in [true, false, true, false] {
        let mut inventory = maps.to_vec();
        inventory.extend_from_slice(&bank);
        let bank_end = inventory.len();
        inventory.extend_from_slice(&extra_roots);
        let fields = if moving {
            LiveB5Source::open(&owner)
                .unwrap()
                .descriptor
                .young_capacity
                + 1
        } else {
            1
        };
        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let value = builder.small(42)?;
            let root = builder.tuple(&vec![value; fields])?;
            builder.select_result(root)
        })
        .unwrap()
        .prepare_same_vm_process_term_build(
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            TermBuildRootMap::from_complete_inventory_ordinals(inventory.len(), Box::new([]))
                .unwrap(),
        )
        .unwrap();
        let cursor = workspace.flat_merge.as_ref().unwrap().young_index_cursor;
        let before = b5_families::physical_identity(&owner).0;
        let commit = owner
            .install_prepared_term_build_with_flat_merge_refresh(
                &domain.lease,
                inventory.clone().into_boxed_slice(),
                RegionSetFragmentInstallVHeapBase::default(),
                plan,
                Some(RegionSetFlatMergeCollectionRefresh::new(
                    GENERATION,
                    &mut workspace,
                    [0, 1],
                    2..bank_end,
                )),
            )
            .unwrap();
        assert_eq!(b5_families::physical_identity(&owner).0 != before, moving);
        if let Some(rewritten) = commit.rewritten_existing_roots {
            inventory = rewritten.into_vec();
        }
        assert_eq!(
            workspace.flat_merge.as_ref().unwrap().young_index_cursor,
            cursor
        );
        assert_eq!(
            &owner.core.as_ref().unwrap().young_cold_slots[..young_order.len()],
            young_order.as_slice()
        );
        maps.copy_from_slice(&inventory[..2]);
        bank = inventory[2..bank_end].to_vec();
        extra_roots = inventory[bank_end..].to_vec();
        assert!(matches!(
            owner
                .advance_flat_map_merge_reuse(
                    &domain.lease,
                    GENERATION,
                    &mut workspace,
                    maps,
                    &mut bank,
                    &capability,
                    4
                )
                .unwrap(),
            RegionSetFlatMapMergeReuseStep::Pending(_)
        ));
        assert_eq!(
            workspace.flat_merge.as_ref().unwrap().young_index_cursor,
            cursor + 4
        );
    }
    collect(
        &mut owner,
        &domain,
        &mut maps,
        &mut bank,
        &mut workspace,
        RegionSetCollectionKind::Minor,
    );
    assert_eq!(workspace.flat_merge.as_ref().unwrap().next_key, 1);
    assert_eq!(workspace.flat_merge.as_ref().unwrap().young_index_cursor, 0);
    assert!(finish(
        &mut owner,
        &domain,
        &capability,
        maps,
        &mut workspace,
        &mut bank,
        4
    ));
    owner.close();
}

#[test]
fn flat_merge_retained_fragment_binding_ages_with_heap_alias_and_releases() {
    for minors in 0..=2 {
        for with_ordinary in [false, true] {
            let domain = Domain::new();
            let qualification = qualification(&domain);
            let capability = qualification.lexical_semantic_capability();
            let fragments = HamtFragmentDomain::new(&domain.vm);
            let (value, _probe) = fragments.sealed_flat_map(&[(1, 10), (2, 20)]);
            let version = publish_persistent_term_mutation(
                crate::ResidentPersistentTermStoreVersion::new(
                    domain.owner.fragment_publication_domain(),
                )
                .put(
                    OwnedTerm::portable_small(7).unwrap(),
                    value
                        .into_owned_roots()
                        .unwrap()
                        .into_terms()
                        .next()
                        .unwrap(),
                )
                .unwrap(),
            );
            let value = version
                .lookup(OwnedTerm::portable_small(7).unwrap())
                .unwrap()
                .unwrap();
            let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
            let mut roots = Vec::new();
            append_canonical_direct_map(&mut owner, &domain, &mut roots, &[(1, 99), (2, 88)]);
            for _ in 0..minors {
                owner
                    .compact_stopped_roots(
                        &domain.lease,
                        RegionSetCollectionKind::Minor,
                        &mut roots,
                    )
                    .unwrap();
            }
            let mut message_roles = vec![value];
            if with_ordinary {
                message_roles.push(
                    fragments
                        .sealed_tuple(&[42])
                        .0
                        .into_owned_roots()
                        .unwrap()
                        .into_terms()
                        .next()
                        .unwrap(),
                );
            }
            let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
                message_roles,
                |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            )
            .unwrap()
            .with_incoming_message_allocation(None);
            let mut imported = owner
                .install_prepared_same_vm_owned_term_import_batch(
                    &domain.lease,
                    roots.clone().into_boxed_slice(),
                    prepared,
                    RegionSetFragmentInstallVHeapBase::default(),
                )
                .unwrap();
            if let Some(rewritten) = imported.rewritten_existing_roots.take() {
                roots = rewritten.into_vec();
            }
            let mut maps = [imported.exported_roots[0], roots[0]];
            // The original unread/signal-held carrier continues to own this exact
            // receipt while execution holds another alias to its Area value.
            let mut alias = maps[0];
            let mut spans = vec![
                imported
                    .fragment_span
                    .take()
                    .expect("new Area support binding belongs to the message Fragment"),
            ]
            .into_boxed_slice();
            drop(imported.literal_area_admissions);
            let keys = owner
                .map_update_direct_flat_shape(maps[0])
                .unwrap()
                .unwrap()
                .keys_tuple;
            let DecodedExecutionWord::External(reference) = keys.decode().unwrap() else {
                panic!("persistent source must borrow its Area")
            };
            let binding = reference.owner_slot() as usize - 1;
            assert_eq!(
                owner.core.as_ref().unwrap().cold[binding].placement,
                HeapObjectPlacement::Fragment
            );
            let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
            let mut bank = Vec::new();
            assert!(finish(
                &mut owner,
                &domain,
                &capability,
                maps,
                &mut workspace,
                &mut bank,
                1
            ));
            assert_eq!(
                owner.core.as_ref().unwrap().cold[binding].placement,
                HeapObjectPlacement::Fragment
            );
            bank.clear();
            for kind in [
                RegionSetCollectionKind::Minor,
                RegionSetCollectionKind::Minor,
                RegionSetCollectionKind::Full,
                RegionSetCollectionKind::Hibernate,
                RegionSetCollectionKind::Minor,
                RegionSetCollectionKind::Minor,
            ] {
                let mut inventory = vec![maps[0], maps[1], alias];
                let before = owner_projection_state(&owner);
                let denied = owner
                    .compact_stopped_roots_with_admitted_layout_and_fragments(
                        &domain.lease,
                        kind,
                        &mut inventory,
                        None,
                        &spans,
                        |_| false,
                        |_| 0,
                    )
                    .unwrap();
                assert!(
                    denied.is_err(),
                    "admission refusal retains its original owner"
                );
                drop(denied);
                assert_eq!(owner_projection_state(&owner), before);
                let collected = owner
                    .compact_stopped_roots_with_admitted_layout_and_fragments(
                        &domain.lease,
                        kind,
                        &mut inventory,
                        None,
                        &spans,
                        |_| true,
                        |_| 0,
                    )
                    .unwrap()
                    .unwrap();
                spans = collected.retained_fragment_spans;
                maps.copy_from_slice(&inventory[..2]);
                alias = inventory[2];
                assert_eq!(alias, maps[0]);
                let source = LiveB5Source::open(&owner).unwrap();
                let DecodedExecutionWord::External(reference) = alias.decode().unwrap() else {
                    panic!("retained binding stays Area-qualified")
                };
                let (slot, _) = source
                    .literal_area_binding(reference, RelocationWordLocation::Root(0))
                    .unwrap();
                let DecodedExecutionWord::Direct(target) = maps[1].decode().unwrap() else {
                    panic!("right map retains its Direct head")
                };
                let (space, start, _) = source
                    .direct_coordinate(target, RelocationWordLocation::Root(1))
                    .unwrap();
                let target_age = match space {
                    DirectSpace::Old => HeapObjectAge::Old,
                    DirectSpace::Young if start < source.descriptor.young_survivor_words => {
                        HeapObjectAge::Survivor
                    }
                    _ => HeapObjectAge::Fresh,
                };
                assert_eq!(
                    slot.age, target_age,
                    "opaque support binding follows ordinary heap aging"
                );
                assert_eq!(slot.placement, HeapObjectPlacement::Fragment);
                literal_area_scan::visit_fragment_allocations(
                    &source,
                    &spans[0],
                    |e| e,
                    |_| Ok::<_, B5RelocationRejection>(()),
                )
                .unwrap();
                assert_heap_stock_matches_census(&owner);
            }
            let (_, release) = version
                .erase(OwnedTerm::portable_small(7).unwrap())
                .unwrap()
                .into_parts();
            let release = release.unwrap();
            release.retire();
            let mut inventory = vec![maps[0], maps[1], alias];
            let full = owner
                .compact_stopped_roots_with_admitted_layout_and_fragments(
                    &domain.lease,
                    RegionSetCollectionKind::Full,
                    &mut inventory,
                    None,
                    &spans,
                    |_| true,
                    |_| 0,
                )
                .unwrap()
                .unwrap();
            spans = full.retained_fragment_spans;
            let area = release.area().unwrap();
            let mut live_bank = Vec::new();
            let mut live_merge = PreparedMapUpdateCandidateSemanticWorkspace::new();
            prove_prefix(
                &mut owner,
                &domain,
                &capability,
                [inventory[0], inventory[1]],
                &mut live_merge,
                &mut live_bank,
                2,
            );
            inventory.extend_from_slice(&live_bank);
            let bank_end = inventory.len();
            let before = owner_projection_state(&owner);
            let failed = owner.copy_retired_literal_area_with_fragments_and_faults(
                &domain.lease,
                &mut inventory,
                area,
                &spans,
                Some(RegionSetFlatMergeCollectionRefresh::new(
                    GENERATION,
                    &mut live_merge,
                    [0, 1],
                    3..bank_end,
                )),
                &RelocationFaultSelector::selected(RelocationFaultPoint::BeforeSwap),
            );
            assert!(failed.is_err());
            assert_eq!(owner_projection_state(&owner), before);
            assert_eq!(live_merge.flat_merge.as_ref().unwrap().next_key, 2);
            literal_area_scan::visit_fragment_allocations(
                &LiveB5Source::open(&owner).unwrap(),
                &spans[0],
                |error| error,
                |_| Ok::<_, B5RelocationRejection>(()),
            )
            .unwrap();
            let copied = owner
                .copy_retired_literal_area_with_flat_merge_refresh(
                    &domain.lease,
                    &mut inventory,
                    area,
                    &spans,
                    Some(RegionSetFlatMergeCollectionRefresh::new(
                        GENERATION,
                        &mut live_merge,
                        [0, 1],
                        3..bank_end,
                    )),
                )
                .unwrap();
            spans = copied.retained_fragment_spans;
            assert_eq!(live_merge.flat_merge.as_ref().unwrap().next_key, 2);
            live_bank = inventory[3..].to_vec();
            assert!(finish(
                &mut owner,
                &domain,
                &capability,
                [inventory[0], inventory[1]],
                &mut live_merge,
                &mut live_bank,
                1
            ));
            inventory.truncate(3);
            assert_eq!(inventory[0], inventory[2]);
            assert!(
                !owner
                    .contains_retired_persistent_literal_references(
                        &domain.lease,
                        &inventory,
                        &release
                    )
                    .unwrap()
            );
            let source = LiveB5Source::open(&owner).unwrap();
            literal_area_scan::visit_fragment_allocations(
                &source,
                &spans[0],
                |e| e,
                |_| Ok::<_, B5RelocationRejection>(()),
            )
            .unwrap();
            assert!(!owner.may_reference_literal_area(area));
            for kind in [
                RegionSetCollectionKind::Full,
                RegionSetCollectionKind::Minor,
                RegionSetCollectionKind::Minor,
            ] {
                let collected = owner
                    .compact_stopped_roots_with_admitted_layout_and_fragments(
                        &domain.lease,
                        kind,
                        &mut inventory,
                        None,
                        &spans,
                        |_| true,
                        |_| 0,
                    )
                    .unwrap()
                    .unwrap();
                spans = collected.retained_fragment_spans;
                assert_eq!(inventory[0], inventory[2]);
                assert!(!owner.may_reference_literal_area(area));
                assert_heap_stock_matches_census(&owner);
            }
            owner.close();
        }
    }
}

#[test]
fn flat_merge_state_admission_refusal_and_custody_preserve_original_progress() {
    let domain = Domain::new();
    let cohort = qualification(&domain);
    let capability = cohort.lexical_semantic_capability();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let mut roots = Vec::new();
    append_canonical_direct_map(&mut owner, &domain, &mut roots, &[(1, 1), (2, 2)]);
    append_canonical_direct_map(
        &mut owner,
        &domain,
        &mut roots,
        &[(1, 11), (2, 22), (3, 33)],
    );
    let maps = [roots[0], roots[1]];
    let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
    let mut bank = Vec::new();
    let before = owner_projection_state(&owner);
    super::super::flat_merge::REFUSE_STATE_ADMISSION.with(|refuse| refuse.set(true));
    assert!(matches!(
        owner
            .advance_flat_map_merge_reuse(
                &domain.lease,
                GENERATION,
                &mut workspace,
                maps,
                &mut bank,
                &capability,
                1
            )
            .unwrap(),
        RegionSetFlatMapMergeReuseStep::Pending(_)
    ));
    assert!(workspace.is_clear());
    assert!(bank.is_empty());
    assert_eq!(owner_projection_state(&owner), before);
    loop {
        let RegionSetFlatMapMergeReuseStep::Pending(step) = owner
            .advance_flat_map_merge_reuse(
                &domain.lease,
                GENERATION,
                &mut workspace,
                maps,
                &mut bank,
                &capability,
                1,
            )
            .unwrap()
        else {
            panic!("pause after one key")
        };
        reserve(&mut workspace, step.progress, &mut bank);
        if workspace.flat_merge.as_ref().unwrap().next_key == 1 {
            break;
        }
    }
    let state_address = &**workspace.flat_merge.as_ref().unwrap() as *const _ as usize;
    let foreign = RegionSetOwner::build_empty(&domain.lease).unwrap();
    assert!(
        workspace
            .prepare_owner_transfer_storage(&foreign, &domain.lease)
            .is_err()
    );
    let forward = workspace
        .prepare_owner_transfer_storage(&owner, &domain.lease)
        .unwrap();
    let inverse = workspace
        .prepare_owner_rollback_storage(&owner, &domain.lease)
        .unwrap();
    let flight = workspace.into_prepared_owner_transfer(forward);
    assert!(
        flight
            .validate_owner_restore(&foreign, &domain.lease)
            .is_err()
    );
    flight
        .validate_owner_restore(&owner, &domain.lease)
        .unwrap();
    let mut workspace = flight.into_prepared_owner_restore(inverse);
    assert_eq!(
        &**workspace.flat_merge.as_ref().unwrap() as *const _ as usize,
        state_address
    );
    assert_eq!(workspace.flat_merge.as_ref().unwrap().next_key, 1);
    assert!(finish(
        &mut owner,
        &domain,
        &capability,
        maps,
        &mut workspace,
        &mut bank,
        1
    ));
    foreign.close();
    owner.close();
}

#[test]
fn flat_merge_rejects_descendant_substitution_during_normal_pending() {
    for stage in [
        DescendantStage::Registered,
        DescendantStage::FirstPending,
        DescendantStage::SecondPending,
    ] {
        for replace_with_scalar in [false, true] {
            check_descendant_substitution(stage, replace_with_scalar);
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum DescendantStage {
    Registered,
    FirstPending,
    SecondPending,
}

fn check_descendant_substitution(stage: DescendantStage, replace_with_scalar: bool) {
    let domain = Domain::new();
    let mut left_key = EtfTerm::SmallInteger(1);
    for _ in 0..80 {
        left_key = EtfTerm::Tuple(vec![left_key]);
    }
    let literal = EtfTerm::Map(vec![(left_key, EtfTerm::SmallInteger(10))]);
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
    let capability = cohort.lexical_semantic_capability();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let value = builder.small(2)?;
        let mut key = value;
        for _ in 0..80 {
            key = builder.tuple(&[key])?;
        }
        let map = builder.canonical_map(
            &[(key, value)],
            CanonicalMapBuildBudget::new(
                1,
                1,
                1_000_000,
                MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES,
            ),
        )?;
        builder.select_result(map)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let built = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap();
    let imported = owner
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([built.exported_root]),
            prepare_module_literal_batch(&cohort, &[0], &domain.lease),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let right = imported
        .rewritten_existing_roots
        .as_deref()
        .map_or(built.exported_root, |roots| roots[0]);
    let maps = [imported.exported_roots[0], right];
    let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
    let mut bank = Vec::new();
    let original_keys = owner
        .map_update_direct_flat_shape(right)
        .unwrap()
        .unwrap()
        .keys_tuple;
    let before = owner_projection_state(&owner);
    let mut substituted = false;
    for _ in 0..20_000 {
        let children = workspace.semantic.pending_rooted_resident_children();
        let paired = matches!(stage, DescendantStage::SecondPending)
            && children[0].is_some()
            && children[1].is_some();
        if paired {
            // Exercise the real two-root admission cut with its existing
            // capacity already available, as on a warmed runtime workspace.
            workspace.resident_roles.try_reserve(2).unwrap();
            workspace.resident_identities.try_reserve(2).unwrap();
        }
        let step = owner.advance_flat_map_merge_reuse(
            &domain.lease,
            GENERATION,
            &mut workspace,
            maps,
            &mut bank,
            &capability,
            if paired { 2 } else { 1 },
        );
        match step {
            Err(_) if substituted => {
                assert_eq!(
                    owner
                        .map_update_direct_flat_shape(right)
                        .unwrap()
                        .unwrap()
                        .keys_tuple,
                    original_keys
                );
                assert_eq!(owner_projection_state(&owner), before);
                owner.close();
                return;
            }
            Err(error) => panic!("unmodified operation refused: {error:?}"),
            Ok(RegionSetFlatMapMergeReuseStep::Pending(step)) => {
                reserve(&mut workspace, step.progress, &mut bank);
                if !substituted {
                    let keys = owner
                        .map_update_direct_flat_shape(maps[1])
                        .unwrap()
                        .unwrap()
                        .keys_tuple;
                    let mut right_outer = ExecutionWord::nil();
                    owner
                        .project_owner_tuple_element_into(keys, 0, &mut right_outer)
                        .unwrap();
                    let left_keys = owner
                        .map_update_direct_flat_shape(maps[0])
                        .unwrap()
                        .unwrap()
                        .keys_tuple;
                    let mut left_outer = ExecutionWord::nil();
                    owner
                        .project_owner_tuple_element_into(left_keys, 0, &mut left_outer)
                        .unwrap();
                    for (index, word) in bank.iter_mut().enumerate().skip(3) {
                        let role = index + 2;
                        let selected = match stage {
                            DescendantStage::Registered => workspace.resident_roles.contains(&role),
                            DescendantStage::FirstPending => {
                                workspace.pending_resident_role == Some(role)
                            }
                            DescendantStage::SecondPending => {
                                workspace.pending_resident_role_after_pair == Some(role)
                            }
                        };
                        if !selected {
                            continue;
                        }
                        let mut matching_other = None;
                        let mut left = left_outer;
                        let mut right = right_outer;
                        for _ in 0..80 {
                            if *word == left {
                                matching_other = Some(right);
                                break;
                            }
                            if *word == right {
                                matching_other = Some(left);
                                break;
                            }
                            let mut next_left = ExecutionWord::nil();
                            let mut next_right = ExecutionWord::nil();
                            if !owner
                                .project_owner_tuple_element_into(left, 0, &mut next_left)
                                .unwrap()
                                || !owner
                                    .project_owner_tuple_element_into(right, 0, &mut next_right)
                                    .unwrap()
                            {
                                break;
                            }
                            left = next_left;
                            right = next_right;
                        }
                        if let Some(other) = matching_other {
                            *word = if replace_with_scalar {
                                owner.small_word(2).unwrap()
                            } else {
                                other
                            };
                            substituted = true;
                            break;
                        }
                    }
                    if substituted && !matches!(stage, DescendantStage::Registered) {
                        let mut inventory = maps.to_vec();
                        inventory.extend_from_slice(&bank);
                        let original = inventory.clone();
                        let end = inventory.len();
                        assert!(
                            owner
                                .compact_stopped_roots_with_flat_merge_refresh(
                                    &domain.lease,
                                    RegionSetCollectionKind::Full,
                                    &mut inventory,
                                    None,
                                    &literal_area_scan::NoRetainedFragments,
                                    Some(RegionSetFlatMergeCollectionRefresh::new(
                                        GENERATION,
                                        &mut workspace,
                                        [0, 1],
                                        2..end
                                    )),
                                    |_| true,
                                    |_| 0,
                                )
                                .is_err(),
                            "pending projected roles must qualify before collection"
                        );
                        assert_eq!(inventory, original);
                        assert_eq!(owner_projection_state(&owner), before);
                    }
                }
            }
            Ok(terminal) if substituted => {
                panic!("substituted {stage:?} descendant reached {terminal:?}")
            }
            Ok(_) => panic!("unmatched keys finished before {stage:?} descendant replacement"),
        }
    }
    panic!("{stage:?} descendant replacement was not exercised")
}

#[test]
fn flat_merge_compound_key_query_keeps_its_descendant_roots_through_gc() {
    let domain = Domain::new();
    let cohort = qualification(&domain);
    let capability = cohort.lexical_semantic_capability();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let mut maps = [ExecutionWord::nil(); 2];
    let mut roots = Vec::new();
    for value in [10, 20] {
        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let mut key = builder.small(7)?;
            for _ in 0..80 {
                key = builder.tuple(&[key])?;
            }
            let value = builder.small(value)?;
            let map = builder.canonical_map(
                &[(key, value)],
                CanonicalMapBuildBudget::new(
                    1,
                    1,
                    1_000_000,
                    MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES,
                ),
            )?;
            builder.select_result(map)
        })
        .unwrap()
        .prepare_same_vm_process_term_build(
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            TermBuildRootMap::from_complete_inventory_ordinals(roots.len(), Box::new([])).unwrap(),
        )
        .unwrap();
        let installed = owner
            .install_prepared_term_build(
                &domain.lease,
                roots.clone().into_boxed_slice(),
                RegionSetFragmentInstallVHeapBase::default(),
                plan,
            )
            .unwrap();
        if let Some(rewritten) = installed.rewritten_existing_roots {
            roots = rewritten.into_vec();
        }
        roots.push(installed.exported_root);
    }
    maps.copy_from_slice(&roots);
    let mut bank = Vec::new();
    let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
    let mut collected = false;
    for _ in 0..20_000 {
        match owner
            .advance_flat_map_merge_reuse(
                &domain.lease,
                GENERATION,
                &mut workspace,
                maps,
                &mut bank,
                &capability,
                8,
            )
            .unwrap()
        {
            RegionSetFlatMapMergeReuseStep::Pending(step) => {
                assert!(step.work <= 8);
                reserve(&mut workspace, step.progress, &mut bank);
                if !collected && bank.len() > 5 {
                    if let Some(role) = workspace
                        .resident_roles
                        .iter()
                        .copied()
                        .find(|role| *role >= 5)
                    {
                        let mut forged = maps.to_vec();
                        forged.extend_from_slice(&bank);
                        forged[role] = maps[0];
                        let original = forged.clone();
                        let before = owner_projection_state(&owner);
                        let end = forged.len();
                        assert!(
                            owner
                                .compact_stopped_roots_with_flat_merge_refresh(
                                    &domain.lease,
                                    RegionSetCollectionKind::Full,
                                    &mut forged,
                                    None,
                                    &literal_area_scan::NoRetainedFragments,
                                    Some(RegionSetFlatMergeCollectionRefresh::new(
                                        GENERATION,
                                        &mut workspace,
                                        [0, 1],
                                        2..end
                                    )),
                                    |_| true,
                                    |_| 0,
                                )
                                .is_err(),
                            "in-flight descendant substitution must reject before collection"
                        );
                        assert_eq!(forged, original);
                        assert_eq!(owner_projection_state(&owner), before);
                    }
                    refuse_collection(&mut owner, &domain, maps, &bank, &mut workspace);
                    collect(
                        &mut owner,
                        &domain,
                        &mut maps,
                        &mut bank,
                        &mut workspace,
                        RegionSetCollectionKind::Full,
                    );
                    collected = true;
                }
            }
            RegionSetFlatMapMergeReuseStep::Reused => {
                assert!(collected);
                owner.close();
                return;
            }
            RegionSetFlatMapMergeReuseStep::NotReusable => {
                panic!("independent compound keys are exactly equal")
            }
        }
    }
    panic!("compound Flat merge did not complete")
}

#[test]
fn flat_merge_equal_key_set_with_different_physical_tuple_cannot_graft() {
    let domain = Domain::new();
    let literal = EtfTerm::Map(vec![
        (EtfTerm::SmallInteger(1), EtfTerm::SmallInteger(10)),
        (EtfTerm::SmallInteger(2), EtfTerm::SmallInteger(20)),
    ]);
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
    let capability = cohort.lexical_semantic_capability();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let mut roots = Vec::new();
    append_canonical_direct_map(&mut owner, &domain, &mut roots, &[(1, 11), (2, 22)]);
    let imported = owner
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            roots.clone().into_boxed_slice(),
            prepare_module_literal_batch(&cohort, &[0], &domain.lease),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    if let Some(rewritten) = imported.rewritten_existing_roots {
        roots = rewritten.into_vec();
    }
    let maps = [imported.exported_roots[0], roots[0]];
    let keys = owner
        .map_update_direct_flat_shape(maps[1])
        .unwrap()
        .unwrap()
        .keys_tuple;
    let source = LiveB5Source::open(&owner).unwrap();
    let DecodedExecutionWord::Direct(reference) = keys.decode().unwrap() else {
        unreachable!()
    };
    let (space, index, _) = source
        .direct_coordinate(reference, RelocationWordLocation::Root(0))
        .unwrap();
    // Reproduce an older producer's physical tuple mismatch without modifying
    // the value fields. Equal key membership cannot authorize this raw graft.
    owner
        .core
        .as_deref_mut()
        .unwrap()
        .direct_mut(space)
        .words
        .swap(index + 1, index + 2);
    let before = owner_projection_state(&owner);
    let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
    let mut bank = Vec::new();
    assert!(!finish(
        &mut owner,
        &domain,
        &capability,
        maps,
        &mut workspace,
        &mut bank,
        1
    ));
    assert_eq!(owner_projection_state(&owner), before);
    assert_eq!(
        owner
            .map_update_direct_flat_shape(maps[1])
            .unwrap()
            .unwrap()
            .keys_tuple,
        keys
    );
    owner.close();
}
