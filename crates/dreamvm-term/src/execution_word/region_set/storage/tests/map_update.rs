//! Map update candidate and point tests.

use super::*;

#[test]
fn map_update_candidate_equality_binds_descendants_without_advancing_the_task() {
    let domain = Domain::new();
    let leaf =
        PersistentRoot::from_nested_store_edge(PersistentNestedStoreEdge::from_shared(Arc::new(
            PersistentMapStore::from_hamt_pairs_last_wins(
                domain.vm.clone(),
                (0..33)
                    .map(|value| (persistent_small(value), persistent_small(value + 1)))
                    .collect(),
            )
            .unwrap(),
        )));
    let middle =
        PersistentRoot::from_nested_store_edge(PersistentNestedStoreEdge::from_shared(Arc::new(
            PersistentMapStore::from_hamt_pairs_last_wins(
                domain.vm.clone(),
                vec![(persistent_small(2), leaf)],
            )
            .unwrap(),
        )));
    let candidate_key =
        PersistentRoot::from_nested_store_edge(PersistentNestedStoreEdge::from_shared(Arc::new(
            PersistentMapStore::from_hamt_pairs_last_wins(
                domain.vm.clone(),
                vec![(persistent_small(1), middle)],
            )
            .unwrap(),
        )));
    let mut pairs = (100..132)
        .map(|value| (persistent_small(value), persistent_small(value + 1)))
        .collect::<Vec<_>>();
    pairs.push((candidate_key.clone(), persistent_small(7)));
    let store =
        Arc::new(PersistentMapStore::from_hamt_pairs_last_wins(domain.vm.clone(), pairs).unwrap());
    let hash = store.map_update_hash_for_test(&candidate_key).unwrap();
    let owner = RegionSetOwner::build(&domain.lease, hamt_only_input(&store, 1, 1)).unwrap();
    let source = external_word(1);
    let receipt = owner
        .prepare_map_update_semantic_plan_receipt(&domain.lease, source, 29, 5)
        .unwrap();

    let large = EtfTerm::Map(
        (0_u8..33)
            .map(|value| {
                (
                    EtfTerm::SmallInteger(value),
                    EtfTerm::SmallInteger(value + 1),
                )
            })
            .collect(),
    );
    let incoming = EtfTerm::Map(vec![(
        EtfTerm::SmallInteger(1),
        EtfTerm::Map(vec![(EtfTerm::SmallInteger(2), large)]),
    )]);
    let cohort = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&incoming)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let selected = cohort.select_role(&cohort.roles()[0]).unwrap();
    let capability = cohort.lexical_semantic_capability();
    let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
    let mut binding_needs = 0_usize;
    let mut pair_needs = 0_usize;
    let mut charged = 0_usize;
    loop {
        let progress = selected
            .with_term_ref(|incoming| {
                owner.start_or_resume_map_update_candidate_equality(
                    &domain.lease,
                    &receipt,
                    source,
                    29,
                    5,
                    hash,
                    0,
                    &mut workspace,
                    None,
                    &capability,
                    PreparedLexicalSemanticOperandRef::Activated(&incoming),
                    None,
                    None,
                    None,
                    1,
                )
            })
            .unwrap()
            .unwrap();
        match progress {
            PreparedMapUpdateCandidateSemanticProgress::Pending { work_charged } => {
                assert_eq!(work_charged, 1);
                charged += work_charged;
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedPairCapacity {
                work_charged, ..
            } => {
                assert_eq!(work_charged, 0);
                pair_needs += 1;
                workspace.try_reserve_pending_pair_capacity().unwrap();
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedBindingCapacity {
                work_charged,
                family: PreparedMapUpdateSemanticBindingCapacity::NestedStore,
            } => {
                assert_eq!(work_charged, 0);
                let tasks = workspace.semantic.pair_tasks.clone();
                let cursor = workspace.semantic.scalar_cursor;
                let repeated = selected
                    .with_term_ref(|incoming| {
                        owner.start_or_resume_map_update_candidate_equality(
                            &domain.lease,
                            &receipt,
                            source,
                            29,
                            5,
                            hash,
                            0,
                            &mut workspace,
                            None,
                            &capability,
                            PreparedLexicalSemanticOperandRef::Activated(&incoming),
                            None,
                            None,
                            None,
                            1,
                        )
                    })
                    .unwrap()
                    .unwrap();
                assert!(matches!(
                    repeated,
                    PreparedMapUpdateCandidateSemanticProgress::NeedBindingCapacity {
                        work_charged: 0,
                        family: PreparedMapUpdateSemanticBindingCapacity::NestedStore,
                    }
                ));
                assert_eq!(workspace.semantic.pair_tasks, tasks);
                assert_eq!(workspace.semantic.scalar_cursor, cursor);
                workspace.try_reserve_pending_binding_capacity().unwrap();
                binding_needs += 1;
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedBindingCapacity {
                family: PreparedMapUpdateSemanticBindingCapacity::Fragment,
                ..
            } => panic!("the nested Store chain must not request a Fragment owner"),
            PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRoot { .. } => {
                panic!("an immutable base candidate must not request a resident root")
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRootPair { .. } => {
                panic!("candidate equality retains singleton root admission")
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedResidentIdentityCapacity { .. }
            | PreparedMapUpdateCandidateSemanticProgress::RetireDuplicateResidentRoot { .. }
            | PreparedMapUpdateCandidateSemanticProgress::NeedHybridScheduleCapacity { .. }
            | PreparedMapUpdateCandidateSemanticProgress::NeedHashCapacity { .. }
            | PreparedMapUpdateCandidateSemanticProgress::ReadyHash { .. }
            | PreparedMapUpdateCandidateSemanticProgress::ReadyMembership { .. }
            | PreparedMapUpdateCandidateSemanticProgress::ReadyRoutedMembership { .. }
            | PreparedMapUpdateCandidateSemanticProgress::ReadyOrder { .. } => {
                panic!("an unrooted immutable comparison has no rooted hash state")
            }
            PreparedMapUpdateCandidateSemanticProgress::Ready {
                work_charged,
                equal,
            } => {
                charged += work_charged;
                assert!(equal);
                break;
            }
        }
    }
    assert!(binding_needs > 0);
    assert!(pair_needs > 0);
    assert!(charged > 0);
    assert_eq!(workspace.retained_state_for_test(), (true, Some(0), 3));
    assert!(workspace.bindings.nested_family_is_capacity_full());

    let mut repeated_binding_needs = 0_usize;
    loop {
        let progress = selected
            .with_term_ref(|incoming| {
                owner.start_or_resume_map_update_candidate_equality(
                    &domain.lease,
                    &receipt,
                    source,
                    29,
                    5,
                    hash,
                    0,
                    &mut workspace,
                    None,
                    &capability,
                    PreparedLexicalSemanticOperandRef::Activated(&incoming),
                    None,
                    None,
                    None,
                    64,
                )
            })
            .unwrap()
            .unwrap();
        match progress {
            PreparedMapUpdateCandidateSemanticProgress::Pending { .. } => {}
            PreparedMapUpdateCandidateSemanticProgress::NeedPairCapacity { .. } => {
                workspace.try_reserve_pending_pair_capacity().unwrap();
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedBindingCapacity { .. } => {
                repeated_binding_needs += 1;
                workspace.try_reserve_pending_binding_capacity().unwrap();
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRoot { .. } => {
                panic!("an immutable base candidate must not request a resident root")
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRootPair { .. } => {
                panic!("candidate equality retains singleton root admission")
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedResidentIdentityCapacity { .. }
            | PreparedMapUpdateCandidateSemanticProgress::RetireDuplicateResidentRoot { .. }
            | PreparedMapUpdateCandidateSemanticProgress::NeedHybridScheduleCapacity { .. }
            | PreparedMapUpdateCandidateSemanticProgress::NeedHashCapacity { .. }
            | PreparedMapUpdateCandidateSemanticProgress::ReadyHash { .. }
            | PreparedMapUpdateCandidateSemanticProgress::ReadyMembership { .. }
            | PreparedMapUpdateCandidateSemanticProgress::ReadyRoutedMembership { .. }
            | PreparedMapUpdateCandidateSemanticProgress::ReadyOrder { .. } => {
                panic!("an unrooted immutable comparison has no rooted hash state")
            }
            PreparedMapUpdateCandidateSemanticProgress::Ready { equal, .. } => {
                assert!(equal);
                break;
            }
        }
    }
    assert_eq!(repeated_binding_needs, 0);
}

#[test]
fn map_update_candidate_equality_queries_resident_overlay_before_base() {
    struct TokenSemantics;

    impl KeySemantics<ResidentMapOriginToken> for TokenSemantics {
        type Error = core::convert::Infallible;
        type Workspace = ();

        fn strict_eq(
            &self,
            left: &ResidentMapOriginToken,
            right: &ResidentMapOriginToken,
            (): &mut (),
        ) -> Result<bool, Self::Error> {
            Ok(left == right)
        }

        fn compare(
            &self,
            left: &ResidentMapOriginToken,
            right: &ResidentMapOriginToken,
            (): &mut (),
        ) -> Result<core::cmp::Ordering, Self::Error> {
            Ok(left.word.raw().cmp(&right.word.raw()))
        }
    }

    struct TokenIdentity;

    impl ValueIdentity<ResidentMapOriginToken> for TokenIdentity {
        fn identical(
            &self,
            stored: &ResidentMapOriginToken,
            incoming: &ResidentMapOriginToken,
        ) -> bool {
            stored == incoming
        }
    }

    let domain = Domain::new();
    let store = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domain.vm.clone(),
            core::iter::once(7)
                .chain(100..133)
                .map(|value| (persistent_small(value), persistent_small(value + 1)))
                .chain(core::iter::once((
                    PersistentRoot::inline(PortableImmediate::nil()),
                    persistent_small(90),
                )))
                .collect(),
        )
        .unwrap(),
    );
    let key = persistent_small(7);
    let hash = store.map_update_hash_for_test(&key).unwrap();
    let key_token = ResidentMapOriginToken {
        word: ExecutionWord::external(
            ExternalKind::Boxed,
            1,
            ResidentMapOriginDescriptor::KEY_OFFSET,
        )
        .unwrap(),
        generation: DescriptorSlotGeneration::INITIAL,
    };
    let value_token = ResidentMapOriginToken {
        word: ExecutionWord::external(
            ExternalKind::Boxed,
            1,
            ResidentMapOriginDescriptor::VALUE_OFFSET,
        )
        .unwrap(),
        generation: DescriptorSlotGeneration::INITIAL,
    };
    // Force the exact-distinct resident key 8 into key 7's test route.
    // Production admission computes each route hash from its qualified
    // key and separately proves that base and overlay keys are disjoint.
    let overlay = match ResidentMapOriginOverlay::empty().map.insert(
        MapKeyHash64::from_raw(hash),
        key_token,
        value_token,
        InsertPolicy::Put,
        &TokenSemantics,
        &mut (),
        &TokenIdentity,
    ) {
        Ok(mutation) => Arc::new(ResidentMapOriginOverlay::hybrid_for_test(mutation.map)),
        Err(_) => panic!("resident overlay fixture must insert"),
    };
    let forest = Arc::new(PersistentSemanticForest::from_store(Arc::clone(&store)).unwrap());
    let descriptor = HamtDescriptor::relocated(
        Arc::clone(&store),
        HamtSemanticAuthority::Hybrid {
            plan: Arc::clone(forest.semantic_plan()),
        },
        overlay,
        BinaryLeaseGeneration::Young,
    );
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![Some(ResidentDescriptorInput::MapOrigin(
                ResidentMapOriginDescriptor::new([
                    ExecutionWord::small(8).unwrap(),
                    ExecutionWord::small(80).unwrap(),
                ]),
            ))]
            .into_boxed_slice(),
            hamt_descriptors: vec![FreshHamtDescriptorInput {
                slot_index: 1,
                descriptor: Some(descriptor),
            }]
            .into_boxed_slice(),
            descriptor_capacity: 2,
        },
    )
    .unwrap();
    let source = external_word(2);
    let (class, bounded_len, generic_hash) = owner
        .with_owner_term_ref(source, |term| {
            (
                term.class(),
                term.bounded_structural_len(0),
                term.exact_hash(),
            )
        })
        .unwrap();
    assert_eq!(class.unwrap(), LexicalTermClass::Map { pairs: 36 });
    assert_eq!(bounded_len.unwrap(), 36);
    let expected_root =
        PersistentRoot::from_nested_store_edge(PersistentNestedStoreEdge::from_shared(Arc::new(
            PersistentMapStore::from_hamt_pairs_last_wins(
                domain.vm.clone(),
                core::iter::once(7)
                    .chain(100..133)
                    .map(|value| (persistent_small(value), persistent_small(value + 1)))
                    .chain([
                        (
                            PersistentRoot::inline(PortableImmediate::nil()),
                            persistent_small(90),
                        ),
                        (persistent_small(8), persistent_small(80)),
                    ])
                    .collect(),
            )
            .unwrap(),
        )));
    assert_eq!(
        generic_hash.unwrap(),
        store.map_update_hash_for_test(&expected_root).unwrap(),
        "hybrid hashing includes the base and resident overlay despite the forced route collision"
    );
    let receipt = owner
        .prepare_map_update_semantic_plan_receipt(&domain.lease, source, 31, 0)
        .unwrap();
    let incoming = domain
        .lease
        .activate_module_literal_image(
            &[
                ModuleLiteralInput::etf(&EtfTerm::SmallInteger(8)),
                ModuleLiteralInput::etf(&EtfTerm::SmallInteger(7)),
            ],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let capability = incoming.lexical_semantic_capability();
    let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
    for (role, candidate, expected) in [(0, 0, true), (1, 0, false), (1, 1, true)] {
        let selected = incoming.select_role(&incoming.roles()[role]).unwrap();
        let mut resident_candidate = None;
        loop {
            let progress = selected
                .with_term_ref(|incoming| {
                    owner.start_or_resume_map_update_candidate_equality(
                        &domain.lease,
                        &receipt,
                        source,
                        31,
                        0,
                        hash,
                        candidate,
                        &mut workspace,
                        None,
                        &capability,
                        PreparedLexicalSemanticOperandRef::Activated(&incoming),
                        None,
                        resident_candidate,
                        None,
                        1,
                    )
                })
                .unwrap()
                .unwrap();
            match progress {
                PreparedMapUpdateCandidateSemanticProgress::Pending { work_charged } => {
                    assert_eq!(work_charged, 1);
                }
                PreparedMapUpdateCandidateSemanticProgress::NeedPairCapacity { .. } => {
                    workspace.try_reserve_pending_pair_capacity().unwrap();
                }
                PreparedMapUpdateCandidateSemanticProgress::NeedBindingCapacity { .. } => {
                    workspace.try_reserve_pending_binding_capacity().unwrap();
                }
                PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRoot {
                    work_charged,
                    need,
                } => {
                    assert_eq!(work_charged, 0);
                    let tasks = workspace.semantic.pair_tasks.clone();
                    let cursor = workspace.semantic.scalar_cursor;
                    let repeated = selected
                        .with_term_ref(|incoming| {
                            owner.start_or_resume_map_update_candidate_equality(
                                &domain.lease,
                                &receipt,
                                source,
                                31,
                                0,
                                hash,
                                candidate,
                                &mut workspace,
                                None,
                                &capability,
                                PreparedLexicalSemanticOperandRef::Activated(&incoming),
                                None,
                                None,
                                None,
                                1,
                            )
                        })
                        .unwrap()
                        .unwrap();
                    let PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRoot {
                        work_charged: repeated_work,
                        need: repeated_need,
                    } = repeated
                    else {
                        panic!("an unfulfilled resident need must repeat")
                    };
                    assert_eq!(repeated_work, 0);
                    assert!(repeated_need.matches(&need));
                    assert_eq!(workspace.semantic.pair_tasks, tasks);
                    assert_eq!(workspace.semantic.scalar_cursor, cursor);
                    let mut occupied_slot = ExecutionWord::small(91).unwrap();
                    assert!(matches!(
                        owner.fulfill_map_update_resident_semantic_root(
                            &domain.lease,
                            source,
                            31,
                            0,
                            &need,
                            &mut occupied_slot,
                        ),
                        Err(PreparedMapUpdateSemanticPlanRejection::Candidate)
                    ));
                    assert_eq!(occupied_slot, ExecutionWord::small(91).unwrap());
                    let mut wrong_generation_slot = ExecutionWord::nil();
                    assert!(matches!(
                        owner.fulfill_map_update_resident_semantic_root(
                            &domain.lease,
                            source,
                            32,
                            0,
                            &need,
                            &mut wrong_generation_slot,
                        ),
                        Err(PreparedMapUpdateSemanticPlanRejection::RoleMismatch)
                    ));
                    assert_eq!(wrong_generation_slot, ExecutionWord::nil());
                    let mut wrong_plan = need.clone();
                    let PreparedMapUpdateResidentSemanticRootLocus::OverlayCandidate {
                        plan, ..
                    } = &mut wrong_plan.locus
                    else {
                        panic!("the route prepared an overlay candidate need")
                    };
                    *plan = Weak::new();
                    let mut wrong_plan_slot = ExecutionWord::nil();
                    assert!(matches!(
                        owner.fulfill_map_update_resident_semantic_root(
                            &domain.lease,
                            source,
                            31,
                            0,
                            &wrong_plan,
                            &mut wrong_plan_slot,
                        ),
                        Err(PreparedMapUpdateSemanticPlanRejection::PlanIdentityMismatch)
                    ));
                    assert_eq!(wrong_plan_slot, ExecutionWord::nil());
                    let mut wrong_route = need.clone();
                    let PreparedMapUpdateResidentSemanticRootLocus::OverlayCandidate {
                        overlay_candidate_count,
                        ..
                    } = &mut wrong_route.locus
                    else {
                        panic!("the route prepared an overlay candidate need")
                    };
                    *overlay_candidate_count += 1;
                    let mut wrong_route_slot = ExecutionWord::nil();
                    assert!(matches!(
                        owner.fulfill_map_update_resident_semantic_root(
                            &domain.lease,
                            source,
                            31,
                            0,
                            &wrong_route,
                            &mut wrong_route_slot,
                        ),
                        Err(PreparedMapUpdateSemanticPlanRejection::Candidate)
                    ));
                    assert_eq!(wrong_route_slot, ExecutionWord::nil());
                    let mut root = ExecutionWord::nil();
                    owner
                        .fulfill_map_update_resident_semantic_root(
                            &domain.lease,
                            source,
                            31,
                            0,
                            &need,
                            &mut root,
                        )
                        .unwrap();
                    resident_candidate = Some(root);
                }
                PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRootPair {
                    ..
                } => panic!("candidate equality retains singleton root admission"),
                PreparedMapUpdateCandidateSemanticProgress::Ready { equal, .. } => {
                    assert_eq!(equal, expected);
                    break;
                }
                PreparedMapUpdateCandidateSemanticProgress::NeedResidentIdentityCapacity {
                    ..
                }
                | PreparedMapUpdateCandidateSemanticProgress::RetireDuplicateResidentRoot {
                    ..
                }
                | PreparedMapUpdateCandidateSemanticProgress::NeedHybridScheduleCapacity {
                    ..
                }
                | PreparedMapUpdateCandidateSemanticProgress::NeedHashCapacity { .. }
                | PreparedMapUpdateCandidateSemanticProgress::ReadyHash { .. }
                | PreparedMapUpdateCandidateSemanticProgress::ReadyMembership { .. }
                | PreparedMapUpdateCandidateSemanticProgress::ReadyRoutedMembership { .. }
                | PreparedMapUpdateCandidateSemanticProgress::ReadyOrder { .. } => {
                    panic!("an unrooted overlay comparison has no rooted hash state")
                }
            }
        }
    }
    assert_eq!(workspace.retained_state_for_test(), (true, Some(1), 0));

    // The resident form can compare the qualified scalar origin directly.
    // It neither publishes a semantic root nor allocates a pair workspace.
    for (incoming_key, expected) in [(8, true), (7, false)] {
        let roots = [source, ExecutionWord::small(incoming_key).unwrap()];
        let progress = owner
            .start_or_resume_map_update_candidate_equality(
                &domain.lease,
                &receipt,
                source,
                31,
                0,
                hash,
                0,
                &mut workspace,
                Some(PreparedMapUpdateResidentRootSet::new(&roots, &[])),
                &capability,
                PreparedLexicalSemanticOperandRef::Resident(roots[1]),
                Some(1),
                None,
                None,
                1,
            )
            .unwrap();
        assert!(matches!(
            progress,
            PreparedMapUpdateCandidateSemanticProgress::Ready {
                work_charged: 1,
                equal,
            } if equal == expected
        ));
        assert!(workspace.is_clear());
    }
    // Exact base candidates use the same scalar equality without opening
    // a semantic source. Force a distinct incoming scalar onto each route
    // to exercise collision inequality as well as successful equality.
    for (key, incoming_word, expected) in [
        (persistent_small(7), ExecutionWord::small(7).unwrap(), true),
        (persistent_small(7), ExecutionWord::nil(), false),
        (
            PersistentRoot::inline(PortableImmediate::nil()),
            ExecutionWord::nil(),
            true,
        ),
        (
            PersistentRoot::inline(PortableImmediate::nil()),
            ExecutionWord::small(7).unwrap(),
            false,
        ),
    ] {
        let route_hash = store.map_update_hash_for_test(&key).unwrap();
        let candidate = usize::from(route_hash == hash);
        let roots = [source, incoming_word];
        let resident_roots = Some(PreparedMapUpdateResidentRootSet::new(&roots, &[]));
        let mut scalar = PreparedMapUpdateCandidateSemanticWorkspace::new();
        let result = owner
            .start_or_resume_map_update_candidate_equality(
                &domain.lease,
                &receipt,
                source,
                31,
                0,
                route_hash,
                candidate,
                &mut scalar,
                resident_roots,
                &capability,
                PreparedLexicalSemanticOperandRef::Resident(incoming_word),
                Some(1),
                None,
                None,
                1,
            )
            .unwrap();
        assert!(
            matches!(result, PreparedMapUpdateCandidateSemanticProgress::Ready {
                work_charged: 1, equal,
            } if equal == expected)
        );
        assert!(scalar.is_clear());
        assert_eq!(scalar.semantic.pair_tasks.capacity(), 0);
        assert!(matches!(
            owner.start_or_resume_map_update_candidate_equality(
                &domain.lease,
                &receipt,
                source,
                32,
                0,
                route_hash,
                candidate,
                &mut scalar,
                resident_roots,
                &capability,
                PreparedLexicalSemanticOperandRef::Resident(incoming_word),
                Some(1),
                None,
                None,
                1,
            ),
            Err(PreparedMapUpdateCandidateSemanticFailure {
                rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                    PreparedMapUpdateSemanticPlanRejection::RoleMismatch,
                ),
                work_charged: 0,
            })
        ));
        assert!(scalar.is_clear());
        assert!(matches!(
            owner.start_or_resume_map_update_candidate_equality(
                &domain.lease,
                &receipt,
                ExecutionWord::nil(),
                31,
                0,
                route_hash,
                candidate,
                &mut scalar,
                None,
                &capability,
                PreparedLexicalSemanticOperandRef::Resident(incoming_word),
                None,
                None,
                None,
                1,
            ),
            Err(PreparedMapUpdateCandidateSemanticFailure {
                rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                    PreparedMapUpdateSemanticPlanRejection::SourceChanged,
                ),
                work_charged: 0,
            })
        ));
        assert!(scalar.is_clear());
    }
    owner.close();
}

#[test]
fn stopped_map_update_point_preserves_source_aliases_and_retries_logical_receipts() {
    let domain = Domain::new();
    let store = persistent_store(&domain);
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            hamt_descriptors: vec![hamt_descriptor_for_store(&store, 0)].into_boxed_slice(),
            descriptor_capacity: 1,
        },
    )
    .unwrap();
    let source = external_word(1);
    let key = ExecutionWord::small(1).unwrap();
    let stored_value = ExecutionWord::small(10).unwrap();
    let changed_value = ExecutionWord::small(11).unwrap();
    let hash = store
        .map_update_hash_for_test(&persistent_small(1))
        .unwrap();

    let no_op_roots = vec![source, source, key, stored_value].into_boxed_slice();
    let no_op = owner
        .prepare_map_update_point_receipt(
            &domain.lease,
            71,
            1,
            source,
            2,
            key,
            3,
            stored_value,
            hash,
            PreparedMapUpdatePointRoute::Base {
                candidate: 0,
                insertion: 0,
            },
        )
        .unwrap();
    let before_no_op = owner_projection_state(&owner);
    let no_op = owner
        .try_install_prepared_nonmoving_map_update_point(
            &domain.lease,
            71,
            no_op_roots,
            no_op,
            None,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap()
        .unwrap_or_else(|_| panic!("an identical base value fits without moving roots"));
    assert_eq!(owner_projection_state(&owner), before_no_op);
    let RegionSetMapUpdatePointCommit::NoOp {
        rewritten_existing_roots: no_op_roots,
        result_root_ordinal: no_op_result_ordinal,
    } = no_op
    else {
        panic!("a raw-identical base value must not publish a result")
    };
    assert_eq!(no_op_result_ordinal, 1);
    assert_eq!(
        no_op_roots
            .iter()
            .map(|word| word.raw())
            .collect::<Vec<_>>(),
        [source.raw(), source.raw(), key.raw(), stored_value.raw()]
    );

    let stale_roots = vec![source, source, key, changed_value].into_boxed_slice();
    let stale = owner
        .prepare_map_update_point_receipt(
            &domain.lease,
            72,
            1,
            source,
            2,
            key,
            3,
            changed_value,
            hash,
            PreparedMapUpdatePointRoute::Base {
                candidate: 0,
                insertion: 0,
            },
        )
        .unwrap();
    let stale = match owner.try_install_prepared_nonmoving_map_update_point(
        &domain.lease,
        73,
        stale_roots,
        stale,
        None,
        RegionSetFragmentInstallVHeapBase::default(),
    ) {
        Ok(_) => panic!("a stale update generation must not install"),
        Err(failure) => failure,
    };
    assert_eq!(
        stale.rejection,
        RegionSetMapUpdatePointRejection::SourceChanged
    );
    assert_eq!(stale.receipt.update_generation, 72);
    assert_eq!(
        stale
            .existing_roots
            .iter()
            .map(|word| word.raw())
            .collect::<Vec<_>>(),
        [source.raw(), source.raw(), key.raw(), changed_value.raw()]
    );

    let changed = owner
        .prepare_map_update_point_receipt(
            &domain.lease,
            74,
            1,
            source,
            2,
            key,
            3,
            changed_value,
            hash,
            PreparedMapUpdatePointRoute::Base {
                candidate: 0,
                insertion: 0,
            },
        )
        .unwrap();
    let before_miss = owner_projection_state(&owner);
    let (changed_roots, changed) = match owner
        .try_install_prepared_nonmoving_map_update_point(
            &domain.lease,
            74,
            vec![source, source, key, changed_value].into_boxed_slice(),
            changed,
            None,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap()
    {
        Err(pending) => pending,
        Ok(_) => panic!("the original exhausted descriptor owner needs complete roots"),
    };
    assert_eq!(owner_projection_state(&owner), before_miss);
    assert_eq!(changed.update_generation, 74);
    assert_eq!(
        changed_roots.as_ref(),
        &[source, source, key, changed_value]
    );
    let changed = owner
        .install_prepared_map_update_point(&domain.lease, 74, changed_roots, changed)
        .unwrap();
    let RegionSetMapUpdatePointCommit::Changed {
        rewritten_existing_roots: roots,
        result_root_ordinal,
        retirement_incident,
        ..
    } = changed
    else {
        panic!("a changed base value must publish a result")
    };
    assert_eq!(result_root_ordinal, 1);
    assert!(!retirement_incident);
    assert_eq!(roots[0].raw(), source.raw());
    assert_ne!(roots[1].raw(), source.raw());
    assert_eq!(roots[2].raw(), key.raw());
    assert_eq!(roots[3].raw(), changed_value.raw());
    let source_descriptor = owner.map_update_hamt_descriptor(roots[0]).unwrap();
    assert_eq!(source_descriptor.store.len(), 1);
    assert!(source_descriptor.origins.is_empty());
    let result_descriptor = owner.map_update_hamt_descriptor(roots[1]).unwrap();
    assert_eq!(result_descriptor.store.len(), 0);
    assert_eq!(result_descriptor.origins.len(), 1);
    let result_lineage = Arc::clone(result_descriptor.origins.lineage.as_ref().unwrap());
    let result_version = PreparedMapUpdateHybridVersion::new(result_descriptor).unwrap();
    let route = result_descriptor
        .origins
        .map
        .prepare_query_route(MapKeyHash64::from_raw(hash))
        .unwrap();
    let candidate = route.candidate(0).unwrap().unwrap();
    let live = LiveB5Source::open(&owner).unwrap();
    for (token, role, expected) in [
        (*candidate.key(), ResidentMapOriginRole::Key, key),
        (
            *candidate.value(),
            ResidentMapOriginRole::Value,
            changed_value,
        ),
    ] {
        let qualified = live
            .qualify_resident_map_origin(
                result_descriptor,
                token,
                role,
                RelocationWordLocation::Root(1),
            )
            .unwrap();
        assert_eq!(qualified.descriptor.child(qualified.offset), Some(expected));
    }

    let overlay_no_op = owner
        .prepare_map_update_point_receipt(
            &domain.lease,
            74,
            1,
            roots[1],
            2,
            roots[2],
            3,
            changed_value,
            hash,
            PreparedMapUpdatePointRoute::Overlay { candidate: 0 },
        )
        .unwrap();
    let overlay_no_op = owner
        .install_prepared_map_update_point(
            &domain.lease,
            74,
            vec![roots[0], roots[1], roots[2], changed_value].into_boxed_slice(),
            overlay_no_op,
        )
        .unwrap();
    let RegionSetMapUpdatePointCommit::NoOp {
        rewritten_existing_roots: overlay_no_op_roots,
        result_root_ordinal: overlay_no_op_result_ordinal,
    } = overlay_no_op
    else {
        panic!("a raw-identical overlay value must not publish a result")
    };
    assert_eq!(overlay_no_op_result_ordinal, 1);
    assert_eq!(overlay_no_op_roots[1].raw(), roots[1].raw());
    assert!(Arc::ptr_eq(
        owner
            .map_update_hamt_descriptor(overlay_no_op_roots[1])
            .unwrap()
            .origins
            .lineage
            .as_ref()
            .unwrap(),
        &result_lineage,
    ));

    let replacement_value = ExecutionWord::small(12).unwrap();
    let replacement = owner
        .prepare_map_update_point_receipt(
            &domain.lease,
            74,
            1,
            roots[1],
            2,
            roots[2],
            3,
            replacement_value,
            hash,
            PreparedMapUpdatePointRoute::Overlay { candidate: 0 },
        )
        .unwrap();
    let replacement = owner
        .install_prepared_map_update_point(
            &domain.lease,
            74,
            vec![roots[0], roots[1], roots[2], replacement_value].into_boxed_slice(),
            replacement,
        )
        .unwrap();
    let RegionSetMapUpdatePointCommit::Changed {
        rewritten_existing_roots: replacement_roots,
        ..
    } = replacement
    else {
        panic!("a changed overlay value must publish a result")
    };
    assert_eq!(replacement_roots[0].raw(), source.raw());
    assert_ne!(replacement_roots[1].raw(), roots[1].raw());
    let replacement_descriptor = owner
        .map_update_hamt_descriptor(replacement_roots[1])
        .unwrap();
    assert!(!Arc::ptr_eq(
        replacement_descriptor.origins.lineage.as_ref().unwrap(),
        &result_lineage,
    ));
    assert!(!result_version.matches(replacement_descriptor));
    assert!(!result_version.matches_logical_after_collection(replacement_descriptor));

    let alias_receipt = owner
        .prepare_map_update_point_receipt(
            &domain.lease,
            74,
            1,
            replacement_roots[1],
            2,
            key,
            2,
            key,
            hash,
            PreparedMapUpdatePointRoute::Overlay { candidate: 0 },
        )
        .unwrap();
    let alias = owner
        .install_prepared_map_update_point(
            &domain.lease,
            74,
            vec![source, replacement_roots[1], key].into_boxed_slice(),
            alias_receipt,
        )
        .unwrap();
    assert!(matches!(
        alias,
        RegionSetMapUpdatePointCommit::Changed { .. }
    ));
    owner.close();
}

#[test]
fn stopped_map_remove_point_reuses_complete_roots_and_preserves_missing_no_op() {
    let domain = Domain::new();
    let store = persistent_store(&domain);
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            hamt_descriptors: vec![hamt_descriptor_for_store(&store, 0)].into_boxed_slice(),
            descriptor_capacity: 1,
        },
    )
    .unwrap();
    let source = external_word(1);
    let key = ExecutionWord::small(1).unwrap();
    let hash = store
        .map_update_hash_for_test(&persistent_small(1))
        .unwrap();
    let receipt = owner
        .prepare_map_remove_point_receipt(
            &domain.lease,
            75,
            0,
            source,
            1,
            key,
            hash,
            PreparedMapUpdatePointRoute::BaseRemove { candidate: 0 },
        )
        .unwrap();
    let before_miss = owner_projection_state(&owner);
    let (local_roots, mut receipt) = match owner
        .try_install_prepared_nonmoving_map_update_point(
            &domain.lease,
            75,
            vec![source, key].into_boxed_slice(),
            receipt,
            None,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap()
    {
        Err(pending) => pending,
        Ok(_) => panic!("the exhausted removal source needs complete roots"),
    };
    assert_eq!(owner_projection_state(&owner), before_miss);
    assert_eq!(local_roots.as_ref(), &[source, key]);
    let complete_roots = vec![source, source, key].into_boxed_slice();
    receipt
        .rebind_root_roles(&local_roots, &complete_roots, [1, 2, 2])
        .unwrap();
    drop(local_roots);
    let commit = owner
        .install_prepared_map_update_point(&domain.lease, 75, complete_roots, receipt)
        .unwrap();
    let RegionSetMapUpdatePointCommit::Changed {
        rewritten_existing_roots: roots,
        result_root_ordinal,
        ..
    } = commit
    else {
        panic!("present base key must produce a new map")
    };
    assert_eq!(result_root_ordinal, 1);
    assert_eq!(roots[0].raw(), source.raw());
    assert_ne!(roots[1].raw(), source.raw());
    assert_eq!(
        owner
            .map_update_hamt_descriptor(roots[0])
            .unwrap()
            .store
            .len(),
        1
    );
    assert_eq!(
        owner
            .map_update_hamt_descriptor(roots[1])
            .unwrap()
            .store
            .len(),
        0
    );

    let before_no_op = owner_projection_state(&owner);
    for aliased_key in [roots[2], roots[1]] {
        let missing = owner
            .prepare_map_remove_point_receipt(
                &domain.lease,
                76,
                0,
                roots[1],
                1,
                aliased_key,
                hash,
                PreparedMapUpdatePointRoute::RemoveMissing,
            )
            .unwrap();
        let missing = owner
            .try_install_prepared_nonmoving_map_update_point(
                &domain.lease,
                76,
                vec![roots[1], aliased_key].into_boxed_slice(),
                missing,
                None,
                RegionSetFragmentInstallVHeapBase::default(),
            )
            .unwrap()
            .unwrap_or_else(|_| panic!("a missing removal needs no moving roots"));
        let RegionSetMapUpdatePointCommit::NoOp {
            rewritten_existing_roots,
            result_root_ordinal,
        } = missing
        else {
            panic!("a missing key must preserve the map, including itself as key");
        };
        assert_eq!(result_root_ordinal, 0);
        assert_eq!(rewritten_existing_roots.as_ref(), &[roots[1], aliased_key]);
        assert_eq!(owner_projection_state(&owner), before_no_op);
    }

    let value = ExecutionWord::small(11).unwrap();
    let replacement = owner
        .prepare_map_update_point_receipt(
            &domain.lease,
            77,
            1,
            roots[0],
            2,
            roots[2],
            3,
            value,
            hash,
            PreparedMapUpdatePointRoute::Base {
                candidate: 0,
                insertion: 0,
            },
        )
        .unwrap();
    let replacement = owner
        .install_prepared_map_update_point(
            &domain.lease,
            77,
            vec![roots[0], roots[0], roots[2], value].into_boxed_slice(),
            replacement,
        )
        .unwrap();
    let RegionSetMapUpdatePointCommit::Changed {
        rewritten_existing_roots: roots,
        ..
    } = replacement
    else {
        panic!("replacement must create a resident overlay")
    };
    assert_eq!(
        owner
            .map_update_hamt_descriptor(roots[1])
            .unwrap()
            .origins
            .len(),
        1
    );
    // Retain a second root to the overlay version across deletion.
    let mut roots = roots;
    roots[0] = roots[1];
    let receipt = owner
        .prepare_map_remove_point_receipt(
            &domain.lease,
            78,
            1,
            roots[1],
            2,
            roots[2],
            hash,
            PreparedMapUpdatePointRoute::OverlayRemove { candidate: 0 },
        )
        .unwrap();
    let removed = owner
        .install_prepared_map_update_point(&domain.lease, 78, roots, receipt)
        .unwrap();
    let RegionSetMapUpdatePointCommit::Changed {
        rewritten_existing_roots: roots,
        ..
    } = removed
    else {
        panic!("present overlay key must produce a new map")
    };
    assert_eq!(
        owner
            .map_update_hamt_descriptor(roots[0])
            .unwrap()
            .origins
            .len(),
        1
    );
    let result = owner.map_update_hamt_descriptor(roots[1]).unwrap();
    assert_eq!(result.store.len(), 0);
    assert_eq!(result.origins.len(), 0);
    owner.close();
}

#[test]
fn stopped_flat_map_remove_point_deletes_exact_pair() {
    let domain = Domain::new();
    let later_name = Atom::from_utf8(b"zz_cold_flat_remove_atom").unwrap();
    let earlier_name = Atom::from_utf8(b"aa_cold_flat_remove_atom").unwrap();
    let later = atom_registry::intern_atom(&later_name);
    let earlier = atom_registry::intern_atom(&earlier_name);
    assert!(later.index() < earlier.index());
    assert!(later.atom().as_str() > earlier.atom().as_str());
    let later_word = ExecutionWord::atom(later.index()).unwrap();
    let earlier_word = ExecutionWord::atom(earlier.index()).unwrap();
    let descriptor = ResidentFlatMapDescriptor::new(
        2,
        FlatMapPhysicalOrder::CanonicalAtBuild,
        vec![
            later_word,
            ExecutionWord::small(30).unwrap(),
            earlier_word,
            ExecutionWord::small(10).unwrap(),
        ]
        .into_boxed_slice(),
    )
    .unwrap();
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![Some(ResidentDescriptorInput::FlatMap(descriptor))]
                .into_boxed_slice(),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 1,
        },
    )
    .unwrap();
    let source = external_word(1);
    let key = earlier_word;
    let receipt = owner
        .prepare_map_remove_point_receipt(
            &domain.lease,
            77,
            1,
            source,
            2,
            key,
            0,
            PreparedMapUpdatePointRoute::FlatRemove {
                pair: 0,
                pair_count: 2,
            },
        )
        .unwrap();
    let commit = owner
        .install_prepared_map_update_point(
            &domain.lease,
            77,
            vec![source, source, key].into_boxed_slice(),
            receipt,
        )
        .unwrap();
    let RegionSetMapUpdatePointCommit::Changed {
        rewritten_existing_roots: roots,
        ..
    } = commit
    else {
        panic!("present flat key must produce a new map")
    };
    assert_eq!(roots[0].raw(), source.raw());
    assert_eq!(
        resident_map_pairs(&owner, roots[1]),
        vec![(later_word, ExecutionWord::small(30).unwrap())]
    );
    owner.close();
}

#[test]
fn stopped_map_remove_point_keeps_33_to_32_boundary_semantics() {
    let domain = Domain::new();
    let store = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domain.vm.clone(),
            (0..33)
                .map(|key| (persistent_small(key), persistent_small(key * 2)))
                .collect(),
        )
        .unwrap(),
    );
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            hamt_descriptors: vec![hamt_descriptor_for_store(&store, 0)].into_boxed_slice(),
            descriptor_capacity: 1,
        },
    )
    .unwrap();
    let source = external_word(1);
    let key = ExecutionWord::small(16).unwrap();
    let hash = store
        .map_update_hash_for_test(&persistent_small(16))
        .unwrap();
    let route = store
        .prepare_map_update_query_route(MapKeyHash64::from_raw(hash))
        .unwrap();
    let candidate = (0..route.candidate_count())
        .find(|candidate| {
            route
                .candidate_key(*candidate)
                .unwrap()
                .as_inline()
                .is_some_and(|value| value.as_small() == Some(16))
        })
        .unwrap();
    let receipt = owner
        .prepare_map_remove_point_receipt(
            &domain.lease,
            79,
            1,
            source,
            2,
            key,
            hash,
            PreparedMapUpdatePointRoute::BaseRemove { candidate },
        )
        .unwrap();
    let commit = owner
        .install_prepared_map_update_point(
            &domain.lease,
            79,
            vec![source, source, key].into_boxed_slice(),
            receipt,
        )
        .unwrap();
    let RegionSetMapUpdatePointCommit::Changed {
        rewritten_existing_roots: roots,
        ..
    } = commit
    else {
        panic!("removing a present key from a 33-entry map changes it")
    };
    assert_eq!(
        owner
            .with_owner_term_ref(roots[0], |value| value.class())
            .unwrap()
            .unwrap(),
        LexicalTermClass::Map { pairs: 33 }
    );
    assert_eq!(
        owner
            .with_owner_term_ref(roots[1], |value| value.class())
            .unwrap()
            .unwrap(),
        LexicalTermClass::Map { pairs: 32 }
    );
    let result = owner.map_update_hamt_descriptor(roots[1]).unwrap();
    assert_eq!(result.store.len(), 32);
    assert_eq!(result.origins.len(), 0);
    let absent = result
        .store
        .prepare_map_update_query_route(MapKeyHash64::from_raw(hash))
        .unwrap();
    assert!((0..absent.candidate_count()).all(|candidate| {
        absent
            .candidate_key(candidate)
            .unwrap()
            .as_inline()
            .is_none_or(|value| value.as_small() != Some(16))
    }));
    owner.close();
}

#[test]
fn large_flat_promotion_scratch_refusal_retains_inputs_for_retry() {
    let hashes: Vec<u64> = (0..64).collect();
    let order: Vec<usize> = (0..65).rev().collect();
    let hash_capacity = hashes.capacity();
    let order_capacity = order.capacity();
    let (failure, hashes, order) = PreparedMapUpdateFlatPromotion::new_with_scratch_reservation(
        hashes,
        order,
        64,
        |scratch, _| scratch.try_reserve_exact(usize::MAX),
    )
    .unwrap_err();
    assert_eq!(failure, RegionSetMapUpdatePointRejection::Allocation);
    assert_eq!(hashes, (0..64).collect::<Vec<u64>>());
    assert_eq!(order, (0..65).rev().collect::<Vec<usize>>());
    assert_eq!(hashes.capacity(), hash_capacity);
    assert_eq!(order.capacity(), order_capacity);
    let promotion = PreparedMapUpdateFlatPromotion::new(hashes, order, 64).unwrap();
    let (hashes, order) = promotion.into_parts();
    assert_eq!(hashes, (0..64).collect::<Vec<u64>>());
    assert_eq!(order, (0..65).rev().collect::<Vec<usize>>());
}

#[test]
fn stopped_flat_map_promotion_preserves_witness_and_exact_collision_order() {
    let domain = Domain::new();
    let hash_store = persistent_store(&domain);

    for insertion in [0_usize, 32] {
        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let mut pairs = Vec::new();
            for key in 0_i64..32 {
                pairs.push((builder.small(key)?, builder.small(key + 100)?));
            }
            let map = builder.canonical_map(
                &pairs,
                CanonicalMapBuildBudget::new(64, 4096, 16384, 1 << 20),
            )?;
            builder.select_result(map)
        })
        .unwrap()
        .prepare_same_vm_process_term_build(
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
        )
        .unwrap();
        const FLAT_MAP_WORDS: usize = 68;
        let mut owner = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young: direct_input_with_capacity(0, FLAT_MAP_WORDS, DirectStartShape::Boxed),
                old: FreshDirectInput::empty(),
                resident_descriptors: Box::new([]),
                hamt_descriptors: Box::new([]),
                descriptor_capacity: 0,
            },
        )
        .unwrap();
        let initial = owner
            .install_prepared_term_build(
                &domain.lease,
                Box::new([]),
                RegionSetFragmentInstallVHeapBase::default(),
                plan,
            )
            .unwrap();
        assert_eq!(initial.constructed_words, FLAT_MAP_WORDS);
        let mut source = initial.exported_root;
        let initial_source = LiveB5Source::open(&owner).unwrap();
        let DecodedExecutionWord::Direct(initial_reference) = source.decode().unwrap() else {
            panic!("the source FlatMap is a direct allocation")
        };
        let (initial_space, initial_start, initial_kind) = initial_source
            .direct_coordinate(initial_reference, RelocationWordLocation::Root(0))
            .unwrap();
        assert_eq!(initial_kind, DirectKind::Boxed);
        let initial_view =
            DirectMapAllocationView::at(&initial_source, initial_space, initial_start)
                .unwrap()
                .expect("the source has a checked direct FlatMap allocation");
        assert_eq!(
            initial_view.kind(),
            DirectMapAllocationKind::FlatMap { pair_count: 32 }
        );
        assert_eq!(initial_source.descriptor.young_len, FLAT_MAP_WORDS);
        assert_eq!(initial_source.descriptor.young_capacity, FLAT_MAP_WORDS);
        let incoming_value = ExecutionWord::small(999).unwrap();
        let incoming_value_after = ExecutionWord::small(1_000).unwrap();
        let incoming_number = if insertion == 0 { -1 } else { 32 };
        let incoming_key = ExecutionWord::small(incoming_number).unwrap();
        let hashes = (0_i64..32)
            .map(|key| {
                hash_store
                    .map_update_hash_for_test(&persistent_small(key))
                    .unwrap()
            })
            .collect::<Vec<_>>();
        let incoming_hash = hash_store
            .map_update_hash_for_test(&persistent_small(incoming_number))
            .unwrap();
        let promotion =
            PreparedMapUpdateFlatPromotion::new(hashes.clone(), (0_usize..33).collect(), 32)
                .unwrap();
        let receipt = owner
            .prepare_map_update_point_receipt(
                &domain.lease,
                120,
                1,
                source,
                2,
                incoming_key,
                3,
                incoming_value,
                incoming_hash,
                PreparedMapUpdatePointRoute::FlatPromote {
                    insertion,
                    pair_count: 32,
                },
            )
            .unwrap();
        let roots = vec![source, source, incoming_key, incoming_value].into_boxed_slice();
        let mut original_identity = owner.root_scan_identity(&domain.lease).unwrap();
        let mut original_allocation = super::b5_families::physical_identity(&owner);
        let commit = if insertion == 0 {
            let mut failure = match owner
                .install_prepared_map_update_point_with_flat_promotion_fault(
                    &domain.lease,
                    120,
                    roots,
                    receipt,
                    promotion,
                    RelocationFaultPoint::BeforeAllocation,
                ) {
                Ok(_) => panic!("the promotion fault must return its exact witness"),
                Err(failure) => failure,
            };
            assert_eq!(
                failure.rejection,
                RegionSetMapUpdatePointRejection::Allocation
            );
            let returned = failure
                .receipt
                .take_flat_promotion()
                .expect("the failed receipt returns the move-only promotion");
            let (returned_hashes, returned_order) = returned.into_parts();
            assert_eq!(returned_hashes, hashes);
            assert_eq!(returned_order, (0_usize..33).collect::<Vec<_>>());
            let returned =
                PreparedMapUpdateFlatPromotion::new(returned_hashes, returned_order, 32).unwrap();
            owner
                .install_prepared_map_update_point_with_flat_promotion(
                    &domain.lease,
                    120,
                    failure.existing_roots,
                    failure.receipt,
                    Some(returned),
                )
                .unwrap()
        } else {
            let (roots, mut receipt) = match owner
                .try_install_prepared_nonmoving_map_update_point(
                    &domain.lease,
                    120,
                    roots,
                    receipt,
                    Some(promotion),
                    RegionSetFragmentInstallVHeapBase::default(),
                )
                .unwrap()
            {
                Err(pending) => pending,
                Ok(_) => panic!("the full cold vector must return the pending promotion"),
            };
            assert!(
                original_identity
                    .same_publication(&owner.root_scan_identity(&domain.lease).unwrap(),)
            );
            assert_eq!(
                super::b5_families::physical_identity(&owner),
                original_allocation
            );
            assert_eq!(
                roots.as_ref(),
                &[source, source, incoming_key, incoming_value]
            );
            assert_eq!(receipt.update_generation, 120);
            let promotion = receipt.take_flat_promotion().unwrap();
            // Reserve an actual direct young tail through stopped growth.
            // The refused promotion keeps its exact witness until retry.
            let before_growth = LiveB5Source::open(&owner).unwrap().descriptor;
            let grown = owner
                .grow_stopped_inner(
                    Some(&domain.lease),
                    roots,
                    B5Growth {
                        young_capacity: before_growth.young_capacity + 256,
                        old_capacity: 0,
                        cold_capacity: before_growth.cold_capacity,
                    },
                    RelocationFaultSelector::default(),
                )
                .unwrap_or_else(|failure| {
                    panic!("promotion reserve growth: {:?}", failure.rejection)
                });
            owner = grown.owner;
            let roots = grown.roots;
            source = roots[0];
            let grown_source = LiveB5Source::open(&owner).unwrap();
            assert_eq!(grown_source.descriptor.young_len, before_growth.young_len);
            assert_eq!(
                grown_source.descriptor.young_capacity,
                before_growth.young_capacity + 256
            );
            assert_eq!(
                grown_source.descriptor.cold_capacity, before_growth.cold_capacity,
                "direct HAMT promotion reserves young words, not descriptor seats"
            );
            original_identity = owner.root_scan_identity(&domain.lease).unwrap();
            original_allocation = super::b5_families::physical_identity(&owner);
            let receipt = owner
                .prepare_map_update_point_receipt(
                    &domain.lease,
                    120,
                    1,
                    roots[1],
                    2,
                    roots[2],
                    3,
                    roots[3],
                    incoming_hash,
                    PreparedMapUpdatePointRoute::FlatPromote {
                        insertion,
                        pair_count: 32,
                    },
                )
                .unwrap();
            owner
                .try_install_prepared_nonmoving_map_update_point(
                    &domain.lease,
                    120,
                    roots,
                    receipt,
                    Some(promotion),
                    RegionSetFragmentInstallVHeapBase::default(),
                )
                .unwrap()
                .unwrap_or_else(|_| panic!("the reserved direct tail fits promotion"))
        };
        let RegionSetMapUpdatePointCommit::Changed {
            rewritten_existing_roots,
            result_root_ordinal,
            retirement_incident,
            ..
        } = commit
        else {
            panic!("a full Flat insertion must publish one HAMT result")
        };
        assert_eq!(result_root_ordinal, 1);
        assert!(!retirement_incident);
        let live_source = LiveB5Source::open(&owner).unwrap();
        let DecodedExecutionWord::Direct(reference) = rewritten_existing_roots[1].decode().unwrap()
        else {
            panic!("the promoted map is a checked direct HAMT head")
        };
        let (space, start, direct_kind) = live_source
            .direct_coordinate(reference, RelocationWordLocation::Root(0))
            .unwrap();
        assert_eq!(direct_kind, DirectKind::Boxed);
        let promoted = DirectMapAllocationView::at(&live_source, space, start)
            .unwrap()
            .expect("the promoted root has a checked direct map allocation");
        assert!(matches!(
            promoted.kind(),
            DirectMapAllocationKind::HamtHead { map_size: 33, .. }
        ));
        if insertion == 32 {
            assert!(
                original_identity
                    .same_publication(&owner.root_scan_identity(&domain.lease).unwrap(),)
            );
            assert_eq!(
                super::b5_families::physical_identity(&owner),
                original_allocation
            );
            assert_eq!(rewritten_existing_roots[0], source);
            assert_eq!(rewritten_existing_roots[2], incoming_key);
            assert_eq!(rewritten_existing_roots[3], incoming_value);
        }
        let mut promoted_pairs = super::resident_map_pairs(&owner, rewritten_existing_roots[1])
            .into_iter()
            .map(|(key, value)| {
                let DecodedExecutionWord::Small(key) = key.decode().unwrap() else {
                    panic!("the promoted fixture has small integer keys")
                };
                let DecodedExecutionWord::Small(value) = value.decode().unwrap() else {
                    panic!("the promoted fixture has small integer values")
                };
                (Some(key), Some(value))
            })
            .collect::<Vec<_>>();
        promoted_pairs.sort_unstable();
        let mut expected_pairs = (0_i64..32)
            .map(|key| (Some(key), Some(key + 100)))
            .collect::<Vec<_>>();
        expected_pairs.push((Some(incoming_number), Some(999)));
        expected_pairs.sort_unstable();
        assert_eq!(promoted_pairs, expected_pairs);
        let replacement = owner
            .prepare_map_update_point_receipt(
                &domain.lease,
                121,
                1,
                rewritten_existing_roots[1],
                2,
                rewritten_existing_roots[2],
                3,
                incoming_value_after,
                incoming_hash,
                PreparedMapUpdatePointRoute::DirectHamtReplace {
                    candidate: 0,
                    pair_count: 33,
                },
            )
            .unwrap();
        let replacement = owner
            .install_prepared_map_update_point(
                &domain.lease,
                121,
                vec![
                    rewritten_existing_roots[0],
                    rewritten_existing_roots[1],
                    rewritten_existing_roots[2],
                    incoming_value_after,
                ]
                .into_boxed_slice(),
                replacement,
            )
            .unwrap();
        assert!(matches!(
            replacement,
            RegionSetMapUpdatePointCommit::Changed { .. }
        ));
        owner.close();
    }

    let mut atoms = (0..33)
        .rev()
        .map(|ordinal| atom_registry::intern(&format!("flat_promotion_collision_{ordinal:02}")))
        .collect::<Vec<_>>();
    atoms.sort_by_key(AtomIndex::index);
    assert!(atoms.windows(2).any(|pair| pair[0].atom() > pair[1].atom()));
    let incoming_atom = atoms[16].clone();
    let source_atoms = atoms
        .iter()
        .enumerate()
        .filter(|(index, _)| *index != 16)
        .map(|(_, atom)| atom.clone())
        .collect::<Vec<_>>();
    let literal = EtfTerm::Map(
        source_atoms
            .iter()
            .enumerate()
            .map(|(ordinal, atom)| {
                (
                    EtfTerm::Atom(atom.atom().clone()),
                    EtfTerm::SmallInteger(u8::try_from(100 + ordinal).unwrap()),
                )
            })
            .collect(),
    );
    let qualification = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&literal)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let literal_area = qualification.resident_literal_area().unwrap().clone();
    literal_area.enable_admission().unwrap();
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: direct_input_with_capacity(0, 512, DirectStartShape::Boxed),
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 0,
        },
    )
    .unwrap();
    let imported = owner
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([]),
            prepare_module_literal_batch(&qualification, &[0], &domain.lease),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let source = imported.exported_roots[0];
    assert_eq!(
        owner.map_update_source_kind(&domain.lease, source).unwrap(),
        PreparedMapUpdateSourceKind::Flat
    );
    assert_eq!(
        owner
            .map_update_flat_pair_count(&domain.lease, source)
            .unwrap(),
        32
    );
    let incoming_key = ExecutionWord::atom(incoming_atom.index()).unwrap();
    let value = ExecutionWord::small(7).unwrap();
    let source_pairs = super::resident_map_pairs(&owner, source);
    assert_eq!(source_pairs.len(), 32);
    let source_names = source_pairs
        .iter()
        .map(|(key, _)| {
            let DecodedExecutionWord::Atom(index) = key.decode().unwrap() else {
                panic!("the literal FlatMap retains each atom key")
            };
            atom_registry::resolve(index).unwrap().name().to_owned()
        })
        .collect::<Vec<_>>();
    assert!(source_names.windows(2).all(|pair| pair[0] < pair[1]));
    let source_values = source_pairs
        .iter()
        .map(|(_, value)| {
            let DecodedExecutionWord::Small(value) = value.decode().unwrap() else {
                panic!("the literal FlatMap retains each distinct small value")
            };
            value
        })
        .collect::<Vec<_>>();
    assert!(source_values.windows(2).all(|pair| pair[0] != pair[1]));
    let source_reader = LiveB5Source::open(&owner).unwrap();
    let DecodedExecutionWord::External(area_reference) = source.decode().unwrap() else {
        panic!("the source remains in its actual module literal area")
    };
    let location = RelocationWordLocation::Root(0);
    let area_kind =
        LiteralAreaMapAllocationView::public_value_kind(&source_reader, area_reference, location)
            .unwrap()
            .unwrap();
    let area_map =
        LiteralAreaMapAllocationView::at(&source_reader, area_reference, area_kind, location)
            .unwrap();
    let key_tuple = match area_map.field_at(2, location).unwrap().unwrap() {
        LiteralAreaMapAllocationField::PublicValue { value } => value,
        _ => panic!("the FlatMap's keys tuple is a public value"),
    };
    let DecodedExecutionWord::External(tuple_reference) = key_tuple.decode().unwrap() else {
        panic!("the source key tuple remains in its immutable literal area")
    };
    let tuple = LiteralAreaObjectView::at(&source_reader, tuple_reference, location).unwrap();
    let first_physical_key = tuple
        .public_value_at(1, location)
        .unwrap()
        .expect("the first tuple element is a key");
    let DecodedExecutionWord::Atom(first_index) = first_physical_key.decode().unwrap() else {
        panic!("the physical tuple begins with an atom")
    };
    assert_eq!(
        atom_registry::resolve(first_index).unwrap().name(),
        source_atoms[0].atom().as_str(),
        "the fixture's physical atom order is registry order, reversed from semantic order"
    );
    assert_ne!(
        atom_registry::resolve(first_index).unwrap().name(),
        source_names[0],
        "the test exercises a nonidentity canonical-to-physical mapping"
    );
    let source_physical_pairs = (0..32)
        .map(|pair| {
            let key = tuple
                .public_value_at(pair + 1, location)
                .unwrap()
                .expect("each physical keys-tuple slot is a key");
            let value = match area_map.field_at(3 + pair, location).unwrap().unwrap() {
                LiteralAreaMapAllocationField::PublicValue { value } => value,
                _ => panic!("each physical Flat value is public"),
            };
            (key, value)
        })
        .collect::<Vec<_>>();
    assert_eq!(source_physical_pairs.len(), 32);

    let hashes = source_physical_pairs
        .iter()
        .map(|(key, _)| {
            let DecodedExecutionWord::Atom(index) = key.decode().unwrap() else {
                panic!("the promotion source keys are atoms")
            };
            let atom = atom_registry::resolve(index).unwrap();
            hash_store
                .map_update_hash_for_test(&PersistentRoot::inline(PortableImmediate::atom(
                    atom.atom_index().atom().clone(),
                )))
                .unwrap()
        })
        .collect::<Vec<_>>();
    let incoming_hash = hash_store
        .map_update_hash_for_test(&PersistentRoot::inline(PortableImmediate::atom(
            incoming_atom.atom().clone(),
        )))
        .unwrap();
    let insertion = source_atoms
        .iter()
        .take_while(|atom| atom.index() < incoming_atom.index())
        .count();
    assert_eq!(insertion, 16);
    let exact_order = (0_usize..33).collect::<Vec<_>>();
    let promotion = PreparedMapUpdateFlatPromotion::new(hashes.clone(), exact_order, 32).unwrap();
    let receipt = owner
        .prepare_map_update_point_receipt(
            &domain.lease,
            122,
            1,
            source,
            2,
            incoming_key,
            3,
            value,
            incoming_hash,
            PreparedMapUpdatePointRoute::FlatPromote {
                insertion,
                pair_count: 32,
            },
        )
        .unwrap();
    let original_identity = owner.root_scan_identity(&domain.lease).unwrap();
    let original_allocation = super::b5_families::physical_identity(&owner);
    let commit = owner
        .try_install_prepared_nonmoving_map_update_point(
            &domain.lease,
            122,
            vec![source, source, incoming_key, value].into_boxed_slice(),
            receipt,
            Some(promotion),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap()
        .unwrap_or_else(|_| panic!("the original collision owner fits promotion"));
    assert!(original_identity.same_publication(&owner.root_scan_identity(&domain.lease).unwrap(),));
    assert_eq!(
        super::b5_families::physical_identity(&owner),
        original_allocation
    );
    let RegionSetMapUpdatePointCommit::Changed {
        rewritten_existing_roots,
        ..
    } = commit
    else {
        panic!("the forced collision promotion must publish")
    };
    assert_eq!(rewritten_existing_roots[0], source);
    assert_eq!(rewritten_existing_roots[2], incoming_key);
    assert_eq!(rewritten_existing_roots[3], value);
    let source = LiveB5Source::open(&owner).unwrap();
    let DecodedExecutionWord::Direct(reference) = rewritten_existing_roots[1].decode().unwrap()
    else {
        panic!("the collision map is a checked direct HAMT head")
    };
    let (space, start, direct_kind) = source
        .direct_coordinate(reference, RelocationWordLocation::Root(0))
        .unwrap();
    assert_eq!(direct_kind, DirectKind::Boxed);
    let promoted = DirectMapAllocationView::at(&source, space, start)
        .unwrap()
        .expect("the collision root has a checked direct map allocation");
    assert!(matches!(
        promoted.kind(),
        DirectMapAllocationKind::HamtHead { map_size: 33, .. }
    ));
    let promoted_word = rewritten_existing_roots[1];
    for ((key, _), hash) in source_physical_pairs.iter().zip(&hashes) {
        let route = owner
            .prepare_direct_hamt_point_candidates(&domain.lease, promoted_word, 124, 1, *hash)
            .unwrap();
        assert_eq!(route.pair_count(), 33);
        let hash_selects_source_key = (0..route.candidate_count()).any(|candidate| {
            owner
                .direct_hamt_point_candidate_key(
                    &domain.lease,
                    promoted_word,
                    124,
                    1,
                    &route,
                    candidate,
                )
                .unwrap()
                .raw()
                == key.raw()
        });
        assert!(
            hash_selects_source_key,
            "each physical source hash still selects its key after promotion"
        );
    }
    let incoming_route = owner
        .prepare_direct_hamt_point_candidates(&domain.lease, promoted_word, 124, 1, incoming_hash)
        .unwrap();
    assert!(
        (0..incoming_route.candidate_count()).any(|candidate| {
            owner
                .direct_hamt_point_candidate_key(
                    &domain.lease,
                    promoted_word,
                    124,
                    1,
                    &incoming_route,
                    candidate,
                )
                .unwrap()
                .raw()
                == incoming_key.raw()
        }),
        "the incoming key remains selectable by its actual hash"
    );
    let promoted_pairs = super::resident_map_pairs(&owner, rewritten_existing_roots[1])
        .into_iter()
        .map(|(word, value)| {
            let DecodedExecutionWord::Atom(index) = word.decode().unwrap() else {
                panic!("every promoted key remains an atom")
            };
            let DecodedExecutionWord::Small(value) = value.decode().unwrap() else {
                panic!("every promoted value remains a distinct small")
            };
            (
                atom_registry::resolve(index).unwrap().name().to_owned(),
                value,
            )
        })
        .collect::<Vec<_>>();
    let physical_names = promoted_pairs
        .iter()
        .map(|(name, _)| name.clone())
        .collect::<Vec<_>>();
    let mut unordered_promoted_pairs = promoted_pairs.clone();
    unordered_promoted_pairs.sort_unstable_by(|left, right| left.0.cmp(&right.0));
    let mut expected_pairs = source_names
        .iter()
        .zip(&source_values)
        .map(|(name, value)| (name.clone(), *value))
        .collect::<Vec<_>>();
    expected_pairs.push((incoming_atom.atom().as_str().to_owned(), 7));
    expected_pairs.sort_unstable_by(|left, right| left.0.cmp(&right.0));
    assert_eq!(unordered_promoted_pairs, expected_pairs);
    let etf_names = owner.with_owner_term_read_loan(|reader| {
        let map = reader
            .etf_encode_source(rewritten_existing_roots[1])
            .unwrap();
        let mut cursor = RegionSetEtfEncodeMapCursor::default();
        let mut names = Vec::new();
        while let Some((key, _)) = reader.etf_encode_map_next(&map, &mut cursor).unwrap() {
            names.push(
                reader
                    .etf_encode_atom(&key)
                    .unwrap()
                    .unwrap()
                    .as_str()
                    .to_owned(),
            );
        }
        names
    });
    assert_eq!(
        etf_names,
        physical_names.into_iter().rev().collect::<Vec<_>>()
    );

    let original_head = rewritten_existing_roots[1];
    let replacement_value = ExecutionWord::small(8).unwrap();
    let replacement = owner
        .prepare_map_update_point_receipt(
            &domain.lease,
            123,
            1,
            rewritten_existing_roots[1],
            2,
            incoming_key,
            3,
            replacement_value,
            incoming_hash,
            PreparedMapUpdatePointRoute::DirectHamtReplace {
                candidate: 0,
                pair_count: 33,
            },
        )
        .unwrap();
    let RegionSetMapUpdatePointCommit::Changed {
        rewritten_existing_roots: retained,
        result_root_ordinal,
        ..
    } = owner
        .try_install_prepared_nonmoving_map_update_point(
            &domain.lease,
            123,
            vec![
                rewritten_existing_roots[0],
                rewritten_existing_roots[1],
                incoming_key,
                replacement_value,
            ]
            .into_boxed_slice(),
            replacement,
            None,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap()
        .unwrap_or_else(|_| panic!("the second collision head fits in the same publication"))
    else {
        panic!("replacing one collision value publishes another direct HAMT head");
    };
    assert!(original_identity.same_publication(&owner.root_scan_identity(&domain.lease).unwrap()));
    assert_ne!(original_head, retained[result_root_ordinal]);
    owner.with_owner_term_read_loan(|reader| {
        let original = reader.etf_encode_source(original_head).unwrap();
        let other = reader
            .etf_encode_source(retained[result_root_ordinal])
            .unwrap();
        let mut cursor = RegionSetEtfEncodeMapCursor::default();
        assert!(
            reader
                .etf_encode_map_next(&original, &mut cursor)
                .unwrap()
                .is_some()
        );
        assert!(matches!(
            reader.etf_encode_map_next(&other, &mut cursor),
            Err(RegionSetTermProjectionRejection::OwnerStorageMalformed)
        ));
    });
    // Keep the former forced-collision control on this same real literal-area
    // source. Distinct actual hashes above check physical source/hash pairing;
    // this run checks the collision list's exact order and reverse ETF walk.
    let mut collision_owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: direct_input_with_capacity(0, 512, DirectStartShape::Boxed),
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 0,
        },
    )
    .unwrap();
    let collision_imported = collision_owner
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([]),
            prepare_module_literal_batch(&qualification, &[0], &domain.lease),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let collision_source = collision_imported.exported_roots[0];
    let collision_source_physical_names = source_physical_pairs
        .iter()
        .map(|(key, _)| {
            let DecodedExecutionWord::Atom(index) = key.decode().unwrap() else {
                panic!("the literal FlatMap physical key is an atom")
            };
            atom_registry::resolve(index).unwrap().name().to_owned()
        })
        .collect::<Vec<_>>();
    let mut collision_order = (0_usize..=32).collect::<Vec<_>>();
    collision_order.sort_unstable_by_key(|output_pair| {
        if *output_pair == insertion {
            incoming_atom.atom().as_str().to_owned()
        } else {
            let source_pair = if *output_pair > insertion {
                *output_pair - 1
            } else {
                *output_pair
            };
            collision_source_physical_names[source_pair].clone()
        }
    });
    let collision_promotion =
        PreparedMapUpdateFlatPromotion::new(vec![9; 32], collision_order, 32).unwrap();
    let collision_receipt = collision_owner
        .prepare_map_update_point_receipt(
            &domain.lease,
            125,
            1,
            collision_source,
            2,
            incoming_key,
            3,
            value,
            9,
            PreparedMapUpdatePointRoute::FlatPromote {
                insertion,
                pair_count: 32,
            },
        )
        .unwrap();
    let collision_commit = collision_owner
        .try_install_prepared_nonmoving_map_update_point(
            &domain.lease,
            125,
            vec![collision_source, collision_source, incoming_key, value].into_boxed_slice(),
            collision_receipt,
            Some(collision_promotion),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap()
        .unwrap_or_else(|_| panic!("the forced collision promotion fits its reserved tail"));
    let RegionSetMapUpdatePointCommit::Changed {
        rewritten_existing_roots: collision_roots,
        ..
    } = collision_commit
    else {
        panic!("the forced collision promotion publishes its HAMT")
    };
    assert_eq!(collision_roots[0], collision_source);
    let collision_pairs = super::resident_map_pairs(&collision_owner, collision_roots[1])
        .into_iter()
        .map(|(word, value)| {
            let DecodedExecutionWord::Atom(index) = word.decode().unwrap() else {
                panic!("the forced collision retains atom keys")
            };
            let DecodedExecutionWord::Small(value) = value.decode().unwrap() else {
                panic!("the forced collision retains small values")
            };
            (
                atom_registry::resolve(index).unwrap().name().to_owned(),
                value,
            )
        })
        .collect::<Vec<_>>();
    let mut expected_collision_pairs = source_names
        .iter()
        .zip(&source_values)
        .map(|(name, value)| (name.clone(), *value))
        .collect::<Vec<_>>();
    expected_collision_pairs.push((incoming_atom.atom().as_str().to_owned(), 7));
    expected_collision_pairs.sort_unstable_by(|left, right| left.0.cmp(&right.0));
    assert_eq!(collision_pairs, expected_collision_pairs);
    let collision_names = collision_pairs
        .iter()
        .map(|(name, _)| name.clone())
        .collect::<Vec<_>>();
    let collision_etf_names = collision_owner.with_owner_term_read_loan(|reader| {
        let map = reader.etf_encode_source(collision_roots[1]).unwrap();
        let mut cursor = RegionSetEtfEncodeMapCursor::default();
        let mut names = Vec::new();
        while let Some((key, _)) = reader.etf_encode_map_next(&map, &mut cursor).unwrap() {
            names.push(
                reader
                    .etf_encode_atom(&key)
                    .unwrap()
                    .unwrap()
                    .as_str()
                    .to_owned(),
            );
        }
        names
    });
    assert_eq!(
        collision_etf_names,
        collision_names.into_iter().rev().collect::<Vec<_>>()
    );
    drop(collision_imported.literal_area_admissions);
    collision_owner.close();
    drop(imported.literal_area_admissions);
    owner.close();
}

#[test]
fn stopped_map_update_point_publishes_exact_binary_vheap_totals() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let binary = fragments.leased_binary_root(
        BinaryStorage::ordinary(Arc::from(vec![0xa5; 65])),
        ObjectKind::Binary,
        520,
        0,
    );
    let store = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domain.vm.clone(),
            vec![(persistent_small(1), binary)],
        )
        .unwrap(),
    );
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            hamt_descriptors: vec![hamt_descriptor_for_store_generation(
                &store,
                0,
                BinaryLeaseGeneration::Old,
            )]
            .into_boxed_slice(),
            descriptor_capacity: 1,
        },
    )
    .unwrap();
    // Spare cold slots and record storage admit a nonmoving point; its
    // new young Store edge must charge the binary beside the old map.
    let grown = owner
        .grow_stopped_inner(
            Some(&domain.lease),
            Box::new([external_word(1)]),
            B5Growth {
                young_capacity: 0,
                old_capacity: 0,
                cold_capacity: 4,
            },
            RelocationFaultSelector::default(),
        )
        .unwrap_or_else(|failure| panic!("binary map reserve: {:?}", failure.rejection));
    owner = grown.owner;
    let source = external_word(1);
    let key = ExecutionWord::small(2).unwrap();
    let value = ExecutionWord::small(29).unwrap();
    let hash = store
        .map_update_hash_for_test(&persistent_small(2))
        .unwrap();
    let receipt = owner
        .prepare_map_update_point_receipt(
            &domain.lease,
            101,
            1,
            source,
            2,
            key,
            3,
            value,
            hash,
            PreparedMapUpdatePointRoute::Missing { insertion: 0 },
        )
        .unwrap();
    let failure = match owner.install_prepared_map_update_point_with_fault(
        &domain.lease,
        101,
        vec![source, source, key, value].into_boxed_slice(),
        receipt,
        RelocationFaultPoint::AfterCandidateValidation,
    ) {
        Ok(_) => panic!("the post-scan fault must not publish"),
        Err(failure) => failure,
    };
    assert_eq!(
        failure.rejection,
        RegionSetMapUpdatePointRejection::OwnerStorage
    );
    assert_eq!(
        owner.scan_binary_vheap(&[source]).unwrap(),
        B5BinaryVHeapScan {
            young_words: 0,
            old_words: 65 / BEAM_WORD_BYTES,
            young_leases: 0,
            old_leases: 1,
        }
    );
    let before = owner.owner_identity().unwrap();
    let commit = owner
        .install_prepared_map_update_point_with_binary_baseline(
            &domain.lease,
            101,
            failure.existing_roots,
            failure.receipt,
            None,
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 0,
                old_binary_words: 65 / BEAM_WORD_BYTES,
            },
        )
        .unwrap();
    assert_eq!(owner.owner_identity().unwrap(), before);
    let RegionSetMapUpdatePointCommit::Changed {
        rewritten_existing_roots,
        result_root_ordinal,
        replacement_young_binary_words,
        replacement_old_binary_words,
        retirement_incident,
        ..
    } = commit
    else {
        panic!("the binary-bearing insertion must publish a result")
    };
    assert_eq!(result_root_ordinal, 1);
    assert_eq!(replacement_young_binary_words, 65 / BEAM_WORD_BYTES);
    assert_eq!(replacement_old_binary_words, 65 / BEAM_WORD_BYTES);
    assert!(!retirement_incident);
    assert_eq!(
        owner.scan_binary_vheap(&rewritten_existing_roots).unwrap(),
        B5BinaryVHeapScan {
            young_words: 65 / BEAM_WORD_BYTES,
            old_words: 65 / BEAM_WORD_BYTES,
            young_leases: 1,
            old_leases: 1,
        }
    );
    assert_eq!(
        owner
            .map_update_hamt_descriptor(rewritten_existing_roots[0])
            .unwrap()
            .generation,
        BinaryLeaseGeneration::Old
    );
    assert_eq!(
        owner
            .map_update_hamt_descriptor(rewritten_existing_roots[1])
            .unwrap()
            .generation,
        BinaryLeaseGeneration::Young
    );
    owner.close();

    // Flat points preserve every physical lease, including an unrelated
    // old lease and a young lease shared by both map values. Logical
    // removal does not perform OTP's off-heap GC sweep.
    let young_payload: Arc<[u8]> = Arc::from(vec![0x31; 65]);
    let old_payload: Arc<[u8]> = Arc::from(vec![0x72; 129]);
    let mut young = FreshDirectInput::empty();
    let young_index = append_direct_object(
        &mut young,
        leased_binary_words(
            ObjectKind::Binary,
            0,
            520,
            1,
            DescriptorSlotGeneration::INITIAL,
        ),
    );
    let mut old = FreshDirectInput::empty();
    let old_index = append_direct_object(
        &mut old,
        leased_binary_words(
            ObjectKind::Binary,
            0,
            1032,
            2,
            DescriptorSlotGeneration::INITIAL,
        ),
    );
    // The separate Old reserve covers both physical direct extents, even
    // though these binary windows exclude most words from term traversal.
    old.capacity = old.words.len() + young.words.len();
    let empty_store =
        Arc::new(PersistentMapStore::from_hamt_pairs_last_wins(domain.vm.clone(), vec![]).unwrap());
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young,
            old,
            resident_descriptors: vec![
                Some(binary_lease(
                    BinaryLeaseGeneration::Young,
                    Arc::clone(&young_payload),
                )),
                Some(binary_lease(
                    BinaryLeaseGeneration::Old,
                    Arc::clone(&old_payload),
                )),
                Some(flat_map(0)),
            ]
            .into_boxed_slice(),
            hamt_descriptors: vec![hamt_descriptor_for_store(&empty_store, 3)].into_boxed_slice(),
            descriptor_capacity: 4,
        },
    )
    .unwrap();
    let capacities = LiveB5Source::open_region_set_detach(&owner)
        .unwrap()
        .descriptor;
    let grown = owner
        .grow_stopped_inner(
            Some(&domain.lease),
            Box::new([external_word(4)]),
            B5Growth {
                young_capacity: capacities.young_capacity,
                old_capacity: capacities.old_capacity,
                cold_capacity: 8,
            },
            RelocationFaultSelector::default(),
        )
        .unwrap_or_else(|failure| panic!("compound map reserve: {:?}", failure.rejection));
    owner = grown.owner;
    let mut binary = owner
        .direct_execution_word_for_test(DirectSpace::Young, young_index, DirectKind::Boxed)
        .unwrap();
    let mut old_binary = owner
        .direct_execution_word_for_test(DirectSpace::Old, old_index, DirectKind::Boxed)
        .unwrap();
    let scan = owner.scan_binary_vheap(&[binary, old_binary]).unwrap();
    let baseline = RegionSetFragmentInstallVHeapBase {
        young_binary_words: scan.young_words,
        old_binary_words: scan.old_words,
    };
    // A compound key and value alias one existing binary lease. The
    // empty Store adds no leases, so physical baseline append is exact.
    let hamt = external_word(4);
    let roots = vec![hamt, binary, binary, old_binary, hamt].into_boxed_slice();
    let receipt = owner
        .prepare_map_update_point_receipt(
            &domain.lease,
            200,
            0,
            hamt,
            1,
            binary,
            2,
            binary,
            7,
            PreparedMapUpdatePointRoute::Missing { insertion: 0 },
        )
        .unwrap();
    let before = owner.owner_identity().unwrap();
    let failure = match owner.install_prepared_map_update_point_with_faults(
        &domain.lease,
        200,
        roots.clone(),
        receipt,
        None,
        Some(baseline),
        &RelocationFaultSelector::selected(RelocationFaultPoint::AfterCandidateValidation),
    ) {
        Ok(_) => panic!("compound point fault must preserve the owner"),
        Err(failure) => failure,
    };
    assert_eq!(owner.owner_identity().unwrap(), before);
    assert_eq!(failure.existing_roots.as_ref(), roots.as_ref());
    let commit = owner
        .install_prepared_map_update_point_with_binary_baseline(
            &domain.lease,
            200,
            failure.existing_roots,
            failure.receipt,
            None,
            baseline,
        )
        .unwrap();
    let RegionSetMapUpdatePointCommit::Changed {
        rewritten_existing_roots,
        replacement_young_binary_words,
        replacement_old_binary_words,
        retirement_incident,
        ..
    } = commit
    else {
        panic!("compound point must append");
    };
    assert_eq!(owner.owner_identity().unwrap(), before);
    assert_eq!(rewritten_existing_roots[1], binary);
    assert_eq!(rewritten_existing_roots[2], binary);
    assert_eq!(rewritten_existing_roots[3], old_binary);
    assert_eq!(rewritten_existing_roots[4], hamt);
    assert_eq!(replacement_young_binary_words, baseline.young_binary_words);
    assert_eq!(replacement_old_binary_words, baseline.old_binary_words);
    assert!(!retirement_incident);
    let result = owner
        .map_update_hamt_descriptor(rewritten_existing_roots[0])
        .unwrap();
    let selected = result
        .origins
        .map
        .prepare_query_route(MapKeyHash64::from_raw(7))
        .unwrap();
    let selected = selected.candidate(0).unwrap().unwrap();
    let live = LiveB5Source::open_region_set_detach(&owner).unwrap();
    for (token, role) in [
        (*selected.key(), ResidentMapOriginRole::Key),
        (*selected.value(), ResidentMapOriginRole::Value),
    ] {
        let child = live
            .qualify_resident_map_origin(result, token, role, RelocationWordLocation::Root(0))
            .unwrap();
        assert_eq!(child.descriptor.child(child.offset), Some(binary));
    }
    let after_scan = owner.scan_binary_vheap(&rewritten_existing_roots).unwrap();
    assert_eq!(after_scan.young_words, baseline.young_binary_words);
    assert_eq!(after_scan.old_words, baseline.old_binary_words);
    let mut map = external_word(3);
    for pair_count in 0..2 {
        let key = ExecutionWord::small((pair_count + 1) as i64).unwrap();
        let receipt = owner
            .prepare_map_update_point_receipt(
                &domain.lease,
                201 + pair_count as u64,
                0,
                map,
                1,
                key,
                2,
                binary,
                0,
                PreparedMapUpdatePointRoute::FlatInsert {
                    insertion: pair_count,
                    pair_count,
                },
            )
            .unwrap();
        let commit = owner
            .install_prepared_map_update_point_with_binary_baseline(
                &domain.lease,
                201 + pair_count as u64,
                vec![map, key, binary, old_binary].into_boxed_slice(),
                receipt,
                None,
                baseline,
            )
            .unwrap();
        let RegionSetMapUpdatePointCommit::Changed {
            rewritten_existing_roots,
            replacement_young_binary_words,
            replacement_old_binary_words,
            retirement_incident,
            ..
        } = commit
        else {
            panic!("the Flat insertion must publish");
        };
        assert_eq!(replacement_young_binary_words, baseline.young_binary_words);
        assert_eq!(replacement_old_binary_words, baseline.old_binary_words);
        assert!(!retirement_incident);
        map = rewritten_existing_roots[0];
        binary = rewritten_existing_roots[2];
        old_binary = rewritten_existing_roots[3];
    }
    let pairs = resident_map_pairs(&owner, map);
    assert_eq!(pairs.len(), 2);
    assert_eq!(pairs[0].1, pairs[1].1);

    for pair_count in (1..=2).rev() {
        let key = ExecutionWord::small((3 - pair_count) as i64).unwrap();
        let generation = 205 - pair_count as u64;
        let roots = vec![map, key, ExecutionWord::nil()].into_boxed_slice();
        let receipt = owner
            .prepare_map_update_point_receipt(
                &domain.lease,
                generation,
                0,
                map,
                1,
                key,
                2,
                ExecutionWord::nil(),
                0,
                PreparedMapUpdatePointRoute::FlatRemove {
                    pair: 0,
                    pair_count,
                },
            )
            .unwrap();
        let (roots, receipt) = if pair_count == 2 {
            let identity = owner.owner_identity().unwrap();
            let before_counts = (
                Arc::strong_count(&young_payload),
                Arc::strong_count(&old_payload),
            );
            let failure = owner.install_prepared_map_update_point_with_faults(
                &domain.lease,
                generation,
                roots.clone(),
                receipt,
                None,
                Some(baseline),
                &RelocationFaultSelector::selected(RelocationFaultPoint::AfterCandidateValidation),
            );
            let failure = match failure {
                Ok(_) => panic!("the Flat post-validation fault must preserve the owner"),
                Err(failure) => failure,
            };
            assert_eq!(failure.existing_roots.as_ref(), roots.as_ref());
            assert_eq!(owner.owner_identity().unwrap(), identity);
            assert_eq!(
                (
                    Arc::strong_count(&young_payload),
                    Arc::strong_count(&old_payload)
                ),
                before_counts,
            );
            (failure.existing_roots, failure.receipt)
        } else {
            (roots, receipt)
        };
        let commit = owner
            .install_prepared_map_update_point_with_binary_baseline(
                &domain.lease,
                generation,
                roots,
                receipt,
                None,
                baseline,
            )
            .unwrap();
        let RegionSetMapUpdatePointCommit::Changed {
            rewritten_existing_roots,
            replacement_young_binary_words,
            replacement_old_binary_words,
            retirement_incident,
            ..
        } = commit
        else {
            panic!("the Flat removal must publish");
        };
        assert_eq!(replacement_young_binary_words, baseline.young_binary_words);
        assert_eq!(replacement_old_binary_words, baseline.old_binary_words);
        assert!(!retirement_incident);
        map = rewritten_existing_roots[0];
    }
    assert!(resident_map_pairs(&owner, map).is_empty());
    assert_eq!(
        owner.scan_binary_vheap(&[map]).unwrap(),
        B5BinaryVHeapScan::default()
    );
    assert_eq!(Arc::strong_count(&young_payload), 2);
    assert_eq!(Arc::strong_count(&old_payload), 2);
    owner.close();
    assert_eq!(Arc::strong_count(&young_payload), 1);
    assert_eq!(Arc::strong_count(&old_payload), 1);
}

#[test]
fn stopped_map_update_point_faults_restore_the_logical_transaction() {
    let domain = Domain::new();
    let store = persistent_store(&domain);
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            hamt_descriptors: vec![hamt_descriptor_for_store(&store, 0)].into_boxed_slice(),
            descriptor_capacity: 1,
        },
    )
    .unwrap();
    let source = external_word(1);
    let key = ExecutionWord::small(1).unwrap();
    let value = ExecutionWord::small(19).unwrap();
    let hash = store
        .map_update_hash_for_test(&persistent_small(1))
        .unwrap();
    let owner_identity = owner.owner_identity().unwrap();
    let requested_bytes = owner.requested_bytes().unwrap();
    let store_owners = Arc::strong_count(&store);
    let faults = [
        RelocationFaultPoint::BeforeAllocation,
        RelocationFaultPoint::AfterHeader,
        RelocationFaultPoint::AfterDescriptor,
        RelocationFaultPoint::BeforeRootAllocation,
        RelocationFaultPoint::AfterRootRewrite(1),
        RelocationFaultPoint::AfterRootRewrite(2),
        RelocationFaultPoint::AfterRootRewrite(3),
        RelocationFaultPoint::AfterRootRewrite(4),
        RelocationFaultPoint::BeforeDescriptorAllocation(1),
        RelocationFaultPoint::AfterDescriptorPayloadClone(1),
        RelocationFaultPoint::AfterDescriptorRecord(1),
        RelocationFaultPoint::AfterDescriptorSlot(1),
        RelocationFaultPoint::AfterDescriptorSlot(2),
        RelocationFaultPoint::AfterDescriptorSlot(3),
        RelocationFaultPoint::BeforeCandidateValidation,
        RelocationFaultPoint::AfterCandidateValidation,
        RelocationFaultPoint::BeforeSwap,
    ];

    for fault in faults {
        let receipt = owner
            .prepare_map_update_point_receipt(
                &domain.lease,
                81,
                1,
                source,
                2,
                key,
                3,
                value,
                hash,
                PreparedMapUpdatePointRoute::Base {
                    candidate: 0,
                    insertion: 0,
                },
            )
            .unwrap();
        let roots = vec![source, source, key, value].into_boxed_slice();
        let failure = match owner.install_prepared_map_update_point_with_fault(
            &domain.lease,
            81,
            roots,
            receipt,
            fault,
        ) {
            Ok(_) => panic!("fault {fault:?} must reject before publication"),
            Err(failure) => failure,
        };
        let expected = if fault == RelocationFaultPoint::BeforeAllocation {
            RegionSetMapUpdatePointRejection::Allocation
        } else {
            RegionSetMapUpdatePointRejection::OwnerStorage
        };
        assert_eq!(failure.rejection, expected);
        assert_eq!(failure.receipt.update_generation, 81);
        assert_eq!(failure.receipt.current_map_role, 1);
        assert_eq!(failure.receipt.key_role, 2);
        assert_eq!(failure.receipt.value_role, 3);
        assert_eq!(failure.receipt.hash, MapKeyHash64::from_raw(hash));
        assert_eq!(
            failure
                .existing_roots
                .iter()
                .map(|word| word.raw())
                .collect::<Vec<_>>(),
            [source.raw(), source.raw(), key.raw(), value.raw()]
        );
        assert_eq!(owner.owner_identity().unwrap(), owner_identity);
        assert_eq!(owner.requested_bytes().unwrap(), requested_bytes);
        assert_eq!(Arc::strong_count(&store), store_owners);
        let descriptor = owner.map_update_hamt_descriptor(source).unwrap();
        assert_eq!(descriptor.store.len(), 1);
        assert!(descriptor.origins.is_empty());
    }

    let receipt = owner
        .prepare_map_update_point_receipt(
            &domain.lease,
            81,
            1,
            source,
            2,
            key,
            3,
            value,
            hash,
            PreparedMapUpdatePointRoute::Base {
                candidate: 0,
                insertion: 0,
            },
        )
        .unwrap();
    let commit = owner
        .install_prepared_map_update_point(
            &domain.lease,
            81,
            vec![source, source, key, value].into_boxed_slice(),
            receipt,
        )
        .unwrap();
    let RegionSetMapUpdatePointCommit::Changed {
        rewritten_existing_roots,
        ..
    } = commit
    else {
        panic!("the changed base value must publish a result")
    };
    assert_ne!(rewritten_existing_roots[1].raw(), source.raw());
    assert_eq!(rewritten_existing_roots[0].raw(), source.raw());
    owner.close();
}

#[test]
fn stopped_map_update_point_preserves_compound_active_writable_aliases() {
    let domain = Domain::new();
    let store = persistent_store(&domain);
    let bytes = (0_u8..65).collect::<Vec<_>>();
    let unrelated_bytes = vec![0xa5; 65];
    let active_descriptor = |payload: &[u8]| {
        let mut descriptor = ResidentBinaryLeaseDescriptor::try_active_writable(256)
            .expect("the active map fixture allocation is bounded");
        descriptor
            .owner
            .append_active_writable(payload, 520, None)
            .expect("the fixture payload fits its active allocation");
        descriptor
    };
    let first_descriptor = active_descriptor(&bytes);
    let unrelated_descriptor = active_descriptor(&unrelated_bytes);
    let mut young = FreshDirectInput::empty();
    let active_index = append_direct_object(
        &mut young,
        active_writable_binary_words(
            ObjectKind::Binary,
            0,
            520,
            first_descriptor.writable_epoch,
            1,
            DescriptorSlotGeneration::INITIAL,
        ),
    );
    let tuple_index = append_direct_object(
        &mut young,
        [
            ObjectStorageWord::header(ObjectKind::Tuple, 1).unwrap(),
            ObjectStorageWord::execution(ExecutionWord::nil()),
        ],
    );
    let unrelated_index = append_direct_object(
        &mut young,
        active_writable_binary_words(
            ObjectKind::Binary,
            0,
            520,
            unrelated_descriptor.writable_epoch,
            2,
            DescriptorSlotGeneration::INITIAL,
        ),
    );
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young,
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(ResidentDescriptorInput::BinaryLease(first_descriptor)),
                Some(ResidentDescriptorInput::BinaryLease(unrelated_descriptor)),
            ]
            .into_boxed_slice(),
            hamt_descriptors: vec![hamt_descriptor_for_store(&store, 2)].into_boxed_slice(),
            descriptor_capacity: 3,
        },
    )
    .unwrap();
    let active = owner
        .direct_execution_word_for_test(DirectSpace::Young, active_index, DirectKind::Boxed)
        .unwrap();
    let tuple = owner
        .direct_execution_word_for_test(DirectSpace::Young, tuple_index, DirectKind::Boxed)
        .unwrap();
    let unrelated = owner
        .direct_execution_word_for_test(DirectSpace::Young, unrelated_index, DirectKind::Boxed)
        .unwrap();
    owner
        .overwrite_direct_execution_for_test(DirectSpace::Young, tuple_index + 1, active)
        .unwrap();
    let source = external_word(3);
    let hash = owner
        .with_owner_term_ref(tuple, |term| term.exact_hash().unwrap())
        .unwrap();
    assert_eq!(
        store
            .prepare_map_update_query_route(MapKeyHash64::from_raw(hash))
            .unwrap()
            .candidate_count(),
        0
    );
    let receipt = owner
        .prepare_map_update_point_receipt(
            &domain.lease,
            91,
            1,
            source,
            2,
            tuple,
            2,
            tuple,
            hash,
            PreparedMapUpdatePointRoute::Missing { insertion: 0 },
        )
        .unwrap();
    let point = owner
        .install_prepared_map_update_point(
            &domain.lease,
            91,
            vec![source, source, tuple, active, unrelated].into_boxed_slice(),
            receipt,
        )
        .unwrap();
    let RegionSetMapUpdatePointCommit::Changed {
        rewritten_existing_roots: point_roots,
        ..
    } = point
    else {
        panic!("the missing key must publish a result")
    };
    assert_eq!(
        active_writable_state(&owner, point_roots[3]),
        (Some(1), 1, true, true, 256, bytes.clone())
    );
    assert_eq!(
        active_writable_state(&owner, point_roots[4]),
        (Some(1), 1, true, true, 256, unrelated_bytes.clone())
    );
    let result_descriptor = owner.map_update_hamt_descriptor(point_roots[1]).unwrap();
    let route = result_descriptor
        .origins
        .map
        .prepare_query_route(MapKeyHash64::from_raw(hash))
        .unwrap();
    let candidate = route.candidate(0).unwrap().unwrap();
    let live = LiveB5Source::open(&owner).unwrap();
    for (token, role) in [
        (*candidate.key(), ResidentMapOriginRole::Key),
        (*candidate.value(), ResidentMapOriginRole::Value),
    ] {
        let qualified = live
            .qualify_resident_map_origin(
                result_descriptor,
                token,
                role,
                RelocationWordLocation::Root(1),
            )
            .unwrap();
        assert_eq!(
            qualified.descriptor.child(qualified.offset),
            Some(point_roots[2])
        );
    }

    let append = owner
        .install_active_writable_append(
            &domain.lease,
            point_roots,
            3,
            OwnedBitstringBytes::try_from_vec(vec![0x5a], 8).unwrap(),
            RegionSetWritableAppendMode::Checked,
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 2 * (256 / BEAM_WORD_BYTES),
                old_binary_words: 0,
            },
        )
        .unwrap();
    assert_eq!(append.copied_bits, 0);
    assert!(!append.retirement_incident);
    let rewritten = append
        .rewritten_existing_roots
        .expect("a nonzero checked append relocates the complete inventory");
    let mut appended_bytes = bytes.clone();
    appended_bytes.push(0x5a);
    assert_eq!(
        active_writable_state(&owner, rewritten[3]),
        (Some(1), 2, true, false, 256, appended_bytes.clone())
    );
    assert_eq!(
        owner
            .with_owner_term_ref(rewritten[3], |binary| { binary.as_binary_bytes().unwrap() })
            .unwrap(),
        Some(bytes.clone()),
        "the map's shared old window keeps its entry extent"
    );
    assert_eq!(
        active_writable_state(&owner, rewritten[4]),
        (Some(1), 1, true, true, 256, unrelated_bytes)
    );
    let mut tuple_child = ExecutionWord::nil();
    owner
        .project_owner_tuple_element_into(rewritten[2], 0, &mut tuple_child)
        .unwrap();
    assert_eq!(tuple_child.raw(), rewritten[3].raw());
    let result_descriptor = owner.map_update_hamt_descriptor(rewritten[1]).unwrap();
    let route = result_descriptor
        .origins
        .map
        .prepare_query_route(MapKeyHash64::from_raw(hash))
        .unwrap();
    let candidate = route.candidate(0).unwrap().unwrap();
    let live = LiveB5Source::open(&owner).unwrap();
    for (token, role) in [
        (*candidate.key(), ResidentMapOriginRole::Key),
        (*candidate.value(), ResidentMapOriginRole::Value),
    ] {
        let qualified = live
            .qualify_resident_map_origin(
                result_descriptor,
                token,
                role,
                RelocationWordLocation::Root(1),
            )
            .unwrap();
        assert_eq!(
            qualified.descriptor.child(qualified.offset),
            Some(rewritten[2])
        );
    }
    assert_eq!(
        active_writable_state(&owner, append.exported_root),
        (Some(2), 2, true, true, 256, appended_bytes)
    );
    owner.close();
}

#[test]
fn map_update_resident_semantic_root_survives_compaction_without_replay() {
    struct TokenSemantics;

    impl KeySemantics<ResidentMapOriginToken> for TokenSemantics {
        type Error = core::convert::Infallible;
        type Workspace = ();

        fn strict_eq(
            &self,
            left: &ResidentMapOriginToken,
            right: &ResidentMapOriginToken,
            (): &mut (),
        ) -> Result<bool, Self::Error> {
            Ok(left == right)
        }

        fn compare(
            &self,
            left: &ResidentMapOriginToken,
            right: &ResidentMapOriginToken,
            (): &mut (),
        ) -> Result<core::cmp::Ordering, Self::Error> {
            Ok(left.word.raw().cmp(&right.word.raw()))
        }
    }

    struct TokenIdentity;

    impl ValueIdentity<ResidentMapOriginToken> for TokenIdentity {
        fn identical(
            &self,
            stored: &ResidentMapOriginToken,
            incoming: &ResidentMapOriginToken,
        ) -> bool {
            stored == incoming
        }
    }

    let domain = Domain::new();
    let candidate_store = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domain.vm.clone(),
            vec![(persistent_small(1), persistent_small(2))],
        )
        .unwrap(),
    );
    let candidate_key = PersistentRoot::from_nested_store_edge(
        PersistentNestedStoreEdge::from_shared(candidate_store),
    );
    let store = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domain.vm.clone(),
            (100..133)
                .map(|value| (persistent_small(value), persistent_small(value + 1)))
                .collect(),
        )
        .unwrap(),
    );
    let hash = store.map_update_hash_for_test(&candidate_key).unwrap();
    let key_token = ResidentMapOriginToken {
        word: ExecutionWord::external(
            ExternalKind::Boxed,
            3,
            ResidentMapOriginDescriptor::KEY_OFFSET,
        )
        .unwrap(),
        generation: DescriptorSlotGeneration::INITIAL,
    };
    let value_token = ResidentMapOriginToken {
        word: ExecutionWord::external(
            ExternalKind::Boxed,
            3,
            ResidentMapOriginDescriptor::VALUE_OFFSET,
        )
        .unwrap(),
        generation: DescriptorSlotGeneration::INITIAL,
    };
    let overlay = match ResidentMapOriginOverlay::empty().map.insert(
        MapKeyHash64::from_raw(hash),
        key_token,
        value_token,
        InsertPolicy::Put,
        &TokenSemantics,
        &mut (),
        &TokenIdentity,
    ) {
        Ok(mutation) => Arc::new(ResidentMapOriginOverlay::hybrid_for_test(mutation.map)),
        Err(_) => panic!("resident overlay fixture must insert"),
    };
    let forest = Arc::new(PersistentSemanticForest::from_store(Arc::clone(&store)).unwrap());
    let descriptor = HamtDescriptor::relocated(
        Arc::clone(&store),
        HamtSemanticAuthority::Hybrid {
            plan: Arc::clone(forest.semantic_plan()),
        },
        overlay,
        BinaryLeaseGeneration::Young,
    );
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(flat_map(0)),
                Some(ResidentDescriptorInput::FlatMap(
                    ResidentFlatMapDescriptor::new(
                        1,
                        FlatMapPhysicalOrder::CanonicalAtBuild,
                        vec![
                            ExecutionWord::small(1).unwrap(),
                            ExecutionWord::small(2).unwrap(),
                        ]
                        .into_boxed_slice(),
                    )
                    .unwrap(),
                )),
                Some(ResidentDescriptorInput::MapOrigin(
                    ResidentMapOriginDescriptor::new([
                        external_word(2),
                        ExecutionWord::small(80).unwrap(),
                    ]),
                )),
            ]
            .into_boxed_slice(),
            hamt_descriptors: vec![FreshHamtDescriptorInput {
                slot_index: 3,
                descriptor: Some(descriptor),
            }]
            .into_boxed_slice(),
            descriptor_capacity: 4,
        },
    )
    .unwrap();
    let mut source = external_word(4);
    let incoming = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&EtfTerm::Map(vec![(
                EtfTerm::SmallInteger(1),
                EtfTerm::SmallInteger(2),
            )]))],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let selected = incoming.select_role(&incoming.roles()[0]).unwrap();
    let capability = incoming.lexical_semantic_capability();
    let receipt = owner
        .prepare_map_update_semantic_plan_receipt(&domain.lease, source, 37, 0)
        .unwrap();
    let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
    let need = loop {
        let progress = selected
            .with_term_ref(|incoming| {
                owner.start_or_resume_map_update_candidate_equality(
                    &domain.lease,
                    &receipt,
                    source,
                    37,
                    0,
                    hash,
                    0,
                    &mut workspace,
                    None,
                    &capability,
                    PreparedLexicalSemanticOperandRef::Activated(&incoming),
                    None,
                    None,
                    None,
                    1,
                )
            })
            .unwrap()
            .unwrap();
        match progress {
            PreparedMapUpdateCandidateSemanticProgress::NeedPairCapacity {
                work_charged: 0,
                ..
            } => workspace.try_reserve_pending_pair_capacity().unwrap(),
            PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRoot {
                work_charged: 0,
                need,
            } => break need,
            PreparedMapUpdateCandidateSemanticProgress::Pending { .. }
            | PreparedMapUpdateCandidateSemanticProgress::NeedBindingCapacity { .. }
            | PreparedMapUpdateCandidateSemanticProgress::Ready { .. }
            | PreparedMapUpdateCandidateSemanticProgress::NeedPairCapacity { .. }
            | PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRoot { .. }
            | PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRootPair { .. }
            | PreparedMapUpdateCandidateSemanticProgress::NeedResidentIdentityCapacity { .. }
            | PreparedMapUpdateCandidateSemanticProgress::RetireDuplicateResidentRoot { .. }
            | PreparedMapUpdateCandidateSemanticProgress::NeedHybridScheduleCapacity { .. }
            | PreparedMapUpdateCandidateSemanticProgress::NeedHashCapacity { .. }
            | PreparedMapUpdateCandidateSemanticProgress::ReadyHash { .. }
            | PreparedMapUpdateCandidateSemanticProgress::ReadyMembership { .. }
            | PreparedMapUpdateCandidateSemanticProgress::ReadyRoutedMembership { .. }
            | PreparedMapUpdateCandidateSemanticProgress::ReadyOrder { .. } => {
                panic!("the resident candidate must block before semantic work")
            }
        }
    };
    let tasks_before = workspace.semantic.pair_tasks.clone();
    let cursor_before = workspace.semantic.scalar_cursor;
    let mut resident_root = ExecutionWord::nil();
    let before_fulfillment = owner_projection_state(&owner);
    assert!(matches!(
        owner.fulfill_map_update_resident_semantic_root(
            &domain.lease,
            source,
            38,
            0,
            &need,
            &mut resident_root,
        ),
        Err(PreparedMapUpdateSemanticPlanRejection::RoleMismatch)
    ));
    assert_eq!(resident_root, ExecutionWord::nil());
    assert_eq!(owner_projection_state(&owner), before_fulfillment);
    owner
        .fulfill_map_update_resident_semantic_root(
            &domain.lease,
            source,
            37,
            0,
            &need,
            &mut resident_root,
        )
        .unwrap();
    assert_ne!(resident_root, ExecutionWord::nil());
    assert_eq!(owner_projection_state(&owner), before_fulfillment);

    let stale_source = source;
    let stale_resident_root = resident_root;
    let mut collected_roots = vec![source, resident_root];
    // The real overlay names private origin slot three. Refuse after
    // either child rewrite, then retry the same complete heap collection.
    for completed in 1..=2 {
        let before = owner_projection_state(&owner);
        let fault = RelocationFaultPoint::AfterDescriptorChildRewrite {
            one_based_slot: 3,
            completed,
        };
        let failure = owner
            .collect_stopped_inner(
                Some(&domain.lease),
                collected_roots.clone().into_boxed_slice(),
                B5CollectionMode::Full,
                None,
                RelocationFaultSelector::selected(fault),
            )
            .err()
            .expect("each private origin child has its original refusal boundary");
        assert!(matches!(failure.rejection,
                B5RelocationRejection::Injected(observed) if observed == fault));
        assert_eq!(owner_projection_state(&failure.owner), before);
        assert_eq!(failure.roots.as_ref(), collected_roots);
        assert_eq!(workspace.semantic.pair_tasks, tasks_before);
        assert_eq!(workspace.semantic.scalar_cursor, cursor_before);
        owner = failure.owner;
    }
    owner
        .compact_stopped_roots(
            &domain.lease,
            RegionSetCollectionKind::Full,
            &mut collected_roots,
        )
        .unwrap();
    source = collected_roots[0];
    resident_root = collected_roots[1];
    assert_ne!(source, stale_source);
    assert_ne!(resident_root, stale_resident_root);
    let rewritten_descriptor = owner.map_update_hamt_descriptor(source).unwrap();
    let rewritten_route = rewritten_descriptor
        .origins
        .map
        .prepare_query_route(MapKeyHash64::from_raw(hash))
        .unwrap();
    let rewritten_token = rewritten_route.candidate(0).unwrap().unwrap().key();
    assert_ne!(*rewritten_token, key_token);
    assert_eq!(workspace.semantic.pair_tasks, tasks_before);
    assert_eq!(workspace.semantic.scalar_cursor, cursor_before);

    let refreshed_receipt = owner
        .prepare_map_update_semantic_plan_receipt(&domain.lease, source, 37, 0)
        .unwrap();
    let mut charged = 0_usize;
    loop {
        let progress = selected
            .with_term_ref(|incoming| {
                owner.start_or_resume_map_update_candidate_equality(
                    &domain.lease,
                    &refreshed_receipt,
                    source,
                    37,
                    0,
                    hash,
                    0,
                    &mut workspace,
                    None,
                    &capability,
                    PreparedLexicalSemanticOperandRef::Activated(&incoming),
                    None,
                    Some(resident_root),
                    None,
                    1,
                )
            })
            .unwrap()
            .unwrap();
        match progress {
            PreparedMapUpdateCandidateSemanticProgress::Pending { work_charged } => {
                assert_eq!(work_charged, 1);
                charged += work_charged;
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedPairCapacity {
                work_charged, ..
            } => {
                charged += work_charged;
                workspace.try_reserve_pending_pair_capacity().unwrap();
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedBindingCapacity { .. } => {
                workspace.try_reserve_pending_binding_capacity().unwrap();
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRoot { .. } => {
                panic!("an inventoried rewritten root must satisfy the retained need")
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRootPair { .. } => {
                panic!("candidate equality retains singleton root admission")
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedResidentIdentityCapacity { .. }
            | PreparedMapUpdateCandidateSemanticProgress::RetireDuplicateResidentRoot { .. }
            | PreparedMapUpdateCandidateSemanticProgress::NeedHybridScheduleCapacity { .. }
            | PreparedMapUpdateCandidateSemanticProgress::NeedHashCapacity { .. }
            | PreparedMapUpdateCandidateSemanticProgress::ReadyHash { .. }
            | PreparedMapUpdateCandidateSemanticProgress::ReadyMembership { .. }
            | PreparedMapUpdateCandidateSemanticProgress::ReadyRoutedMembership { .. }
            | PreparedMapUpdateCandidateSemanticProgress::ReadyOrder { .. } => {
                panic!("the unrooted compaction fixture has no rooted hash state")
            }
            PreparedMapUpdateCandidateSemanticProgress::Ready {
                work_charged,
                equal,
            } => {
                charged += work_charged;
                assert!(equal);
                break;
            }
        }
    }
    assert!(charged > 0);

    let distinct = PreparedTermBuildPlan::build(0, |builder, _| {
        let value = builder.small(17)?;
        let left = builder.tuple(&[value])?;
        let right = builder.tuple(&[value])?;
        let later = builder.small(18)?;
        let ordered_left = builder.tuple(&[left, value])?;
        let ordered_right = builder.tuple(&[left, later])?;
        let result = builder.tuple(&[left, right, ordered_left, ordered_right])?;
        builder.select_result(result)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(collected_roots.len(), Box::new([]))
            .unwrap(),
    )
    .unwrap();
    let distinct = owner
        .install_prepared_term_build(
            &domain.lease,
            collected_roots.into_boxed_slice(),
            RegionSetFragmentInstallVHeapBase::default(),
            distinct,
        )
        .unwrap();
    let mut left = ExecutionWord::nil();
    let mut right = ExecutionWord::nil();
    owner
        .project_owner_tuple_element_into(distinct.exported_root, 0, &mut left)
        .unwrap();
    owner
        .project_owner_tuple_element_into(distinct.exported_root, 1, &mut right)
        .unwrap();
    assert_ne!(left, right);
    for purpose in [
        PreparedLexicalSemanticPurpose::ExactEquality,
        PreparedLexicalSemanticPurpose::EquivalentEquality,
        PreparedLexicalSemanticPurpose::TotalOrder,
        PreparedLexicalSemanticPurpose::ArithmeticOrder,
    ] {
        for (right, aliased) in [(left, true), (right, false)] {
            let mut roots = vec![left, right];
            let mut pair = PreparedMapUpdateCandidateSemanticWorkspace::new();
            let mut first_work = None;
            for _ in 0..16 {
                let progress = owner
                    .start_or_resume_map_update_semantic_pair(
                        &domain.lease,
                        39,
                        &mut pair,
                        PreparedMapUpdateResidentRootSet::new(&roots, &[]),
                        &capability,
                        purpose,
                        PreparedLexicalSemanticOperandRef::Resident(roots[0]),
                        Some(0),
                        None,
                        PreparedLexicalSemanticOperandRef::Resident(roots[1]),
                        Some(1),
                        None,
                        1,
                    )
                    .unwrap();
                match progress {
                    PreparedMapUpdateCandidateSemanticProgress::NeedPairCapacity {
                        work_charged: 0,
                        ..
                    } => pair.try_reserve_pending_pair_capacity().unwrap(),
                    PreparedMapUpdateCandidateSemanticProgress::NeedResidentIdentityCapacity {
                        work_charged: 0,
                    } => pair
                        .try_reserve_pending_resident_identity_capacity()
                        .unwrap(),
                    progress => {
                        first_work = Some(progress);
                        break;
                    }
                }
            }
            let first_work = first_work.expect("root identity admission remains bounded");
            if aliased {
                assert!(
                    matches!(
                        first_work,
                        PreparedMapUpdateCandidateSemanticProgress::Pending { work_charged: 1 }
                    ),
                    "the identity visit consumes its bounded slice: {first_work:?}"
                );
                let complete = owner
                    .start_or_resume_map_update_semantic_pair(
                        &domain.lease,
                        39,
                        &mut pair,
                        PreparedMapUpdateResidentRootSet::new(&roots, &[]),
                        &capability,
                        purpose,
                        PreparedLexicalSemanticOperandRef::Resident(roots[0]),
                        Some(0),
                        None,
                        PreparedLexicalSemanticOperandRef::Resident(roots[1]),
                        Some(1),
                        None,
                        1,
                    )
                    .unwrap();
                assert!(
                    matches!(
                        complete,
                        PreparedMapUpdateCandidateSemanticProgress::Ready {
                            work_charged: 0,
                            equal: true,
                        } | PreparedMapUpdateCandidateSemanticProgress::ReadyOrder {
                            work_charged: 0,
                            order: core::cmp::Ordering::Equal,
                        }
                    ),
                    "completion follows the already charged identity visit: {complete:?}"
                );
                // The upper terminal consumer retires the exact receipt
                // after accepting the semantic result.
                pair.clear();
            } else {
                assert!(matches!(
                    first_work,
                    PreparedMapUpdateCandidateSemanticProgress::Pending { work_charged: 1 }
                ));
                assert!(matches!(
                    try_finish_map_update_semantic_pair_for_test(
                        &owner,
                        &domain.lease,
                        &capability,
                        39,
                        &mut pair,
                        &mut roots,
                        purpose,
                        0,
                        1,
                        None,
                        1,
                    )
                    .unwrap(),
                    PreparedLexicalSemanticResult::Equality(true)
                        | PreparedLexicalSemanticResult::Ordering(core::cmp::Ordering::Equal)
                ));
            }
        }
    }
    // Equal nested aliases do not decide the enclosing tuple order:
    // its later scalar sibling still supplies the non-equal result.
    let mut ordered_left = ExecutionWord::nil();
    let mut ordered_right = ExecutionWord::nil();
    owner
        .project_owner_tuple_element_into(distinct.exported_root, 2, &mut ordered_left)
        .unwrap();
    owner
        .project_owner_tuple_element_into(distinct.exported_root, 3, &mut ordered_right)
        .unwrap();
    for purpose in [
        PreparedLexicalSemanticPurpose::TotalOrder,
        PreparedLexicalSemanticPurpose::ArithmeticOrder,
    ] {
        let mut roots = vec![ordered_left, ordered_right];
        let mut pair = PreparedMapUpdateCandidateSemanticWorkspace::new();
        assert!(matches!(
            try_finish_map_update_semantic_pair_for_test(
                &owner,
                &domain.lease,
                &capability,
                40,
                &mut pair,
                &mut roots,
                purpose,
                0,
                1,
                None,
                1,
            )
            .unwrap(),
            PreparedLexicalSemanticResult::Ordering(core::cmp::Ordering::Less)
        ));
    }
    owner.close();
}

#[test]
fn stopped_direct_hamt_growth_retries_and_preserves_process_and_literal_subtrees() {
    fn rows(owner: &RegionSetOwner, root: ExecutionWord) -> Vec<(i64, i64)> {
        owner
            .with_owner_term_ref(root, |term| {
                let mut result = Vec::new();
                term.visit_map_entries(|key, value| {
                    let value = value.as_small().unwrap_or_else(|| {
                        assert_eq!(
                            value.with_binary_bytes(|bytes| bytes.len()).unwrap(),
                            Some(65)
                        );
                        -1
                    });
                    result.push((key.as_small().unwrap(), value));
                    true
                })
                .unwrap()
                .unwrap();
                result.sort_unstable();
                result
            })
            .unwrap()
    }

    for literal in [false, true] {
        for operation in 0..3 {
            let domain = Domain::new();
            let fragments = HamtFragmentDomain::new(&domain.vm);
            let binary = fragments.leased_binary_root(
                BinaryStorage::ordinary(Arc::from(vec![0xa5; 65])),
                ObjectKind::Binary,
                520,
                0,
            );
            let mut pairs = vec![(persistent_small(0), binary)];
            pairs.extend((1..64).map(|key| (persistent_small(key), persistent_small(key * 2))));
            let store = Arc::new(
                PersistentMapStore::from_hamt_pairs_last_wins(domain.vm.clone(), pairs).unwrap(),
            );
            let edge = PersistentNestedStoreEdge::from_shared(Arc::clone(&store));
            let (fragment, _) = seal_nested_store_owned_fragment(&domain.lease, &edge).unwrap();
            let mut owned: Vec<_> = fragment.into_owned_roots().unwrap().into_terms().collect();
            // Exercise both original process nodes and off-path links into a
            // retained immutable literal area through their real import paths.
            let version = literal.then(|| {
                publish_persistent_term_mutation(
                    crate::ResidentPersistentTermStoreVersion::new(
                        domain.owner.fragment_publication_domain(),
                    )
                    .put(
                        OwnedTerm::portable_small(777).unwrap(),
                        owned.pop().unwrap(),
                    )
                    .unwrap(),
                )
            });
            if let Some(version) = &version {
                owned.push(
                    version
                        .lookup(OwnedTerm::portable_small(777).unwrap())
                        .unwrap()
                        .unwrap(),
                );
            }
            let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
                owned,
                |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            )
            .unwrap();
            let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
            let imported = owner
                .install_prepared_same_vm_owned_term_import_batch(
                    &domain.lease,
                    Box::new([]),
                    prepared,
                    RegionSetFragmentInstallVHeapBase::default(),
                )
                .unwrap();
            let mut roots = imported.exported_roots.to_vec();
            owner
                .compact_stopped_roots(
                    &domain.lease,
                    RegionSetCollectionKind::Hibernate,
                    &mut roots,
                )
                .unwrap();
            let source = roots[0];
            let (root, pair_count) = owner.map_update_direct_hamt_shape(source).unwrap().unwrap();
            assert_eq!(pair_count, 64);
            assert_eq!(
                matches!(root, DirectHamtNodeRef::LiteralArea { .. }),
                literal
            );
            if operation == 0 {
                let key = ExecutionWord::small(8).unwrap();
                let value = ExecutionWord::small(16).unwrap();
                let hash = store
                    .map_update_hash_for_test(&persistent_small(8))
                    .unwrap();
                let route_source = LiveB5Source::open_region_set_detach(&owner).unwrap();
                let route = direct_hamt_point_route_from_node(
                    &route_source,
                    root,
                    MapKeyHash64::from_raw(hash),
                )
                .unwrap();
                let candidate = (0..route.candidate_count())
                    .find(|candidate| {
                        route.candidate_key(&route_source, *candidate).unwrap() == key
                    })
                    .unwrap();
                let receipt = owner
                    .prepare_map_update_point_receipt(
                        &domain.lease,
                        399,
                        1,
                        source,
                        2,
                        key,
                        3,
                        value,
                        hash,
                        PreparedMapUpdatePointRoute::DirectHamtReplace {
                            candidate,
                            pair_count,
                        },
                    )
                    .unwrap();
                let before = owner_projection_state(&owner);
                let before_words = owner.heap_word_observation();
                let publication = owner.root_scan_identity(&domain.lease).unwrap();
                let commit = owner
                    .install_prepared_map_update_point(
                        &domain.lease,
                        399,
                        vec![source, source, key, value].into_boxed_slice(),
                        receipt,
                    )
                    .unwrap();
                let RegionSetMapUpdatePointCommit::NoOp {
                    rewritten_existing_roots,
                    result_root_ordinal,
                } = commit
                else {
                    panic!("a raw-identical Direct HAMT replacement is a no-op")
                };
                assert_eq!(result_root_ordinal, 1);
                assert_eq!(
                    rewritten_existing_roots
                        .iter()
                        .map(|word| word.raw())
                        .collect::<Vec<_>>(),
                    [source.raw(), source.raw(), key.raw(), value.raw()]
                );
                assert_eq!(owner_projection_state(&owner), before);
                assert_eq!(owner.heap_word_observation(), before_words);
                assert!(
                    publication.same_publication(&owner.root_scan_identity(&domain.lease).unwrap())
                );
            }
            let descriptor = owner_projection_state(&owner).descriptor;
            assert_eq!(descriptor.young_len, descriptor.young_capacity);
            let original_rows = rows(&owner, source);
            let baseline = owner.scan_binary_vheap(&[source]).unwrap();
            let key_number = if operation == 1 { 64 } else { 8 };
            let key = ExecutionWord::small(key_number).unwrap();
            let value = ExecutionWord::small(999).unwrap();
            let hash = store
                .map_update_hash_for_test(&persistent_small(key_number))
                .unwrap();
            let live = LiveB5Source::open_region_set_detach(&owner).unwrap();
            let route =
                direct_hamt_point_route_from_node(&live, root, MapKeyHash64::from_raw(hash))
                    .unwrap();
            let candidate = (0..route.candidate_count())
                .find(|candidate| route.candidate_key(&live, *candidate).unwrap() == key);
            let selected = match operation {
                0 => PreparedMapUpdatePointRoute::DirectHamtReplace {
                    candidate: candidate.unwrap(),
                    pair_count,
                },
                1 => {
                    let insertion = match route.terminal {
                        DirectHamtPointTerminal::EmptySlot => {
                            PreparedDirectHamtInsertRoute::EmptySlot
                        }
                        DirectHamtPointTerminal::Leaf(_) => {
                            let existing = route.candidate_key(&live, 0).unwrap();
                            let existing = owner
                                .with_owner_term_ref(existing, |term| term.as_small())
                                .unwrap()
                                .unwrap();
                            PreparedDirectHamtInsertRoute::SplitLeaf {
                                existing_hash: store
                                    .map_update_hash_for_test(&persistent_small(existing))
                                    .unwrap(),
                            }
                        }
                        DirectHamtPointTerminal::Collision { .. } => {
                            panic!("distinct small hashes must not fully collide in this fixture")
                        }
                    };
                    PreparedMapUpdatePointRoute::DirectHamtInsert {
                        pair_count,
                        route: insertion,
                    }
                }
                _ => PreparedMapUpdatePointRoute::DirectHamtRemove {
                    candidate: candidate.unwrap(),
                    pair_count,
                },
            };
            let receipt = owner
                .prepare_map_update_point_receipt(
                    &domain.lease,
                    400,
                    1,
                    source,
                    2,
                    key,
                    3,
                    value,
                    hash,
                    selected,
                )
                .unwrap();
            let complete = vec![source, source, key, value].into_boxed_slice();
            let before = owner_projection_state(&owner);
            let before_words = owner.heap_word_observation();
            let publication = owner.root_scan_identity(&domain.lease).unwrap();
            let pending = owner
                .try_install_prepared_nonmoving_map_update_point(
                    &domain.lease,
                    400,
                    complete,
                    receipt,
                    None,
                    RegionSetFragmentInstallVHeapBase {
                        young_binary_words: baseline.young_words,
                        old_binary_words: baseline.old_words,
                    },
                )
                .unwrap();
            let (mut roots, mut receipt) = match pending {
                Err(pending) => pending,
                Ok(_) => panic!("the full direct tail must request the complete inventory"),
            };
            assert_eq!(owner_projection_state(&owner), before);
            for fault in [
                RelocationFaultPoint::BeforeAllocation,
                RelocationFaultPoint::AfterRootRewrite(1),
                RelocationFaultPoint::AfterCandidateValidation,
                RelocationFaultPoint::BeforeSwap,
            ] {
                let failure = match owner.install_prepared_map_update_point_with_faults(
                    &domain.lease,
                    400,
                    roots,
                    receipt,
                    None,
                    None,
                    &RelocationFaultSelector::selected(fault),
                ) {
                    Err(failure) => failure,
                    Ok(_) => panic!("a refused moving point must return its original transaction"),
                };
                assert_eq!(
                    failure.rejection,
                    if fault == RelocationFaultPoint::BeforeAllocation {
                        RegionSetMapUpdatePointRejection::Allocation
                    } else {
                        RegionSetMapUpdatePointRejection::OwnerStorage
                    }
                );
                assert_eq!(owner_projection_state(&owner), before);
                assert_eq!(
                    failure.existing_roots.as_ref(),
                    &[source, source, key, value]
                );
                roots = failure.existing_roots;
                receipt = failure.receipt;
            }
            let commit = owner
                .install_prepared_map_update_point(&domain.lease, 400, roots, receipt)
                .unwrap();
            let RegionSetMapUpdatePointCommit::Changed {
                rewritten_existing_roots: mut roots,
                allocation_words,
                replacement_young_binary_words,
                replacement_old_binary_words,
                retirement_incident,
                ..
            } = commit
            else {
                panic!("the changed point must publish");
            };
            assert!(!retirement_incident);
            assert!(allocation_words > 0);
            let after_words = owner.heap_word_observation();
            assert_eq!(
                after_words.young_words - before_words.young_words,
                allocation_words
            );
            assert_eq!(after_words.old_words, before_words.old_words);
            assert!(
                !publication.same_publication(&owner.root_scan_identity(&domain.lease).unwrap())
            );
            if !literal {
                assert!(
                    owner
                        .with_owner_term_ref(source, |term| term.class())
                        .is_err()
                );
            }
            assert_ne!(
                owner_projection_state(&owner).backing_identity,
                before.backing_identity
            );
            assert_eq!(replacement_young_binary_words, baseline.young_words);
            assert_eq!(replacement_old_binary_words, baseline.old_words);
            let mut expected = original_rows.clone();
            match operation {
                0 => {
                    expected
                        .iter_mut()
                        .find(|(key, _)| *key == key_number)
                        .unwrap()
                        .1 = 999
                }
                1 => expected.push((64, 999)),
                _ => expected.retain(|(key, _)| *key != key_number),
            }
            expected.sort_unstable();
            assert_eq!(rows(&owner, roots[0]), original_rows);
            assert_eq!(rows(&owner, roots[1]), expected);
            // A second path copy fits the admitted tail without changing the
            // owner publication or visiting any extra root inventory.
            if operation == 0 {
                let source = roots[1];
                let value = ExecutionWord::small(1_000).unwrap();
                let receipt = owner
                    .prepare_map_update_point_receipt(
                        &domain.lease,
                        401,
                        0,
                        source,
                        1,
                        roots[2],
                        2,
                        value,
                        hash,
                        selected,
                    )
                    .unwrap();
                let identity = owner.owner_identity().unwrap();
                let commit = owner
                    .try_install_prepared_nonmoving_map_update_point(
                        &domain.lease,
                        401,
                        Box::new([source, roots[2], value]),
                        receipt,
                        None,
                        RegionSetFragmentInstallVHeapBase {
                            young_binary_words: baseline.young_words,
                            old_binary_words: baseline.old_words,
                        },
                    )
                    .unwrap()
                    .unwrap_or_else(|_| panic!("the grown direct tail fits another replacement"));
                assert_eq!(owner.owner_identity().unwrap(), identity);
                let RegionSetMapUpdatePointCommit::Changed {
                    rewritten_existing_roots,
                    ..
                } = commit
                else {
                    panic!("the replacement changes");
                };
                roots[1] = rewritten_existing_roots[0];
                expected
                    .iter_mut()
                    .find(|(key, _)| *key == key_number)
                    .unwrap()
                    .1 = 1_000;
            }
            for kind in [
                RegionSetCollectionKind::Full,
                RegionSetCollectionKind::Minor,
            ] {
                owner
                    .compact_stopped_roots(&domain.lease, kind, &mut roots)
                    .unwrap();
                assert_eq!(rows(&owner, roots[0]), original_rows);
                assert_eq!(rows(&owner, roots[1]), expected);
            }
            owner.close();
        }
    }
}
