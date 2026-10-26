//! Map semantic pair and lexical comparison tests.

use super::*;

fn append_canonical_direct_map(
    owner: &mut RegionSetOwner,
    domain: &Domain,
    roots: &mut Vec<ExecutionWord>,
    pairs: &[(i64, i64)],
) -> usize {
    let inventory_len = roots.len();
    let ordinals = (0..inventory_len).collect::<Vec<_>>().into_boxed_slice();
    let plan = PreparedTermBuildPlan::build(inventory_len, |builder, _| {
        let mut values = Vec::with_capacity(pairs.len());
        for &(key, value) in pairs {
            values.push((builder.small(key)?, builder.small(value)?));
        }
        let pair_count = pairs.len().max(1);
        let map = builder.canonical_map(
            &values,
            CanonicalMapBuildBudget::new(
                pair_count,
                pair_count.saturating_mul(pair_count),
                1_000_000,
                MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES,
            ),
        )?;
        builder.select_result(map)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(inventory_len, ordinals).unwrap(),
    )
    .unwrap();
    let mut commit = owner
        .install_prepared_term_build(
            &domain.lease,
            roots.clone().into_boxed_slice(),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap();
    if let Some(rewritten) = commit.rewritten_existing_roots.take() {
        *roots = rewritten.into_vec();
    }
    roots.push(commit.exported_root);
    roots.len() - 1
}

#[test]
fn operand_local_loader_key_order_separates_root_atoms_from_exact_descendants() {
    let domain = Domain::new();
    let later_name = Atom::from_utf8(b"zz_loader_workspace_root_atom").expect("valid test atom");
    let earlier_name = Atom::from_utf8(b"aa_loader_workspace_root_atom").expect("valid test atom");
    let later = atom_registry::intern_atom(&later_name);
    let earlier = atom_registry::intern_atom(&earlier_name);
    assert!(later.index() < earlier.index());
    assert!(later.atom().as_str() > earlier.atom().as_str());

    let literals = [
        EtfTerm::Atom(later_name.clone()),
        EtfTerm::Atom(earlier_name.clone()),
        EtfTerm::Tuple(vec![EtfTerm::Atom(later_name.clone())]),
        EtfTerm::Tuple(vec![EtfTerm::Atom(earlier_name.clone())]),
        EtfTerm::List {
            elements: vec![EtfTerm::Atom(later_name)],
            tail: Box::new(EtfTerm::Nil),
        },
        EtfTerm::List {
            elements: vec![EtfTerm::Atom(earlier_name)],
            tail: Box::new(EtfTerm::Nil),
        },
    ];
    let inputs = literals
        .iter()
        .map(ModuleLiteralInput::etf)
        .collect::<Vec<_>>();
    let cohort = domain
        .lease
        .activate_module_literal_image(&inputs, module_literal_activation_identity(), |atom| {
            Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom))
        })
        .unwrap();
    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    assert_eq!(
        finish_activated_order(
            &owner,
            &cohort,
            0,
            1,
            PreparedLexicalSemanticPurpose::LoaderMapKeyOrder,
            1,
        ),
        (core::cmp::Ordering::Less, 0),
        "only the root Atom pair follows registry order"
    );
    assert_eq!(
        finish_activated_order(
            &owner,
            &cohort,
            2,
            3,
            PreparedLexicalSemanticPurpose::LoaderMapKeyOrder,
            1,
        )
        .0,
        core::cmp::Ordering::Greater,
        "tuple descendants use exact atom-name order"
    );
    assert_eq!(
        finish_activated_order(
            &owner,
            &cohort,
            4,
            5,
            PreparedLexicalSemanticPurpose::LoaderMapKeyOrder,
            1,
        )
        .0,
        core::cmp::Ordering::Greater,
        "list descendants use exact atom-name order"
    );
    owner.close();
}

#[test]
fn operand_local_loader_key_order_uses_nested_flat_virtual_schedule() {
    let domain = Domain::new();
    let z_name = Atom::from_utf8(b"zz_loader_workspace_nested_atom").expect("valid test atom");
    let a_name = Atom::from_utf8(b"aa_loader_workspace_nested_atom").expect("valid test atom");
    let z = atom_registry::intern_atom(&z_name);
    let a = atom_registry::intern_atom(&a_name);
    assert!(z.index() < a.index());
    assert!(z.atom().as_str() > a.atom().as_str());

    let left = EtfTerm::Map(vec![
        (EtfTerm::Atom(a_name.clone()), EtfTerm::SmallInteger(1)),
        (EtfTerm::Atom(z_name.clone()), EtfTerm::SmallInteger(9)),
    ]);
    let right = EtfTerm::Map(vec![
        (EtfTerm::Atom(a_name), EtfTerm::SmallInteger(2)),
        (EtfTerm::Atom(z_name), EtfTerm::SmallInteger(1)),
    ]);
    let cohort = domain
        .lease
        .activate_module_literal_image(
            &[
                ModuleLiteralInput::etf(&left),
                ModuleLiteralInput::etf(&right),
            ],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let (loader_order, pending) = finish_activated_order(
        &owner,
        &cohort,
        0,
        1,
        PreparedLexicalSemanticPurpose::LoaderMapKeyOrder,
        1,
    );
    assert_eq!(
        loader_order,
        core::cmp::Ordering::Greater,
        "the registry-first Z value decides before the name-first A value"
    );
    assert!(pending > 1, "the nested comparison must resume in place");
    owner.close();
}

#[test]
fn operand_local_exact_equality_is_one_pass_bounded_and_revalidates_receipts() {
    const ARITY: usize = 257;

    let domain = Domain::new();
    let literal = EtfTerm::Tuple(vec![EtfTerm::Nil; ARITY]);
    let cohort = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&literal)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let input = FreshB5Input {
        young: direct_input(ARITY + 1, DirectStartShape::Boxed),
        old: FreshDirectInput::empty(),
        resident_descriptors: Box::new([]),
        hamt_descriptors: Box::new([]),
        descriptor_capacity: 0,
    };
    let mut owner = RegionSetOwner::build(&domain.lease, input).unwrap();
    let resident = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let mut workspace = PreparedLexicalSemanticWorkspace::new();

    workspace.try_reserve_pair_capacity(1, 0).unwrap();
    let mut charged = 0usize;
    let mut capacity_yields = 0usize;
    loop {
        match resume_activated_equality(
            &owner,
            &mut workspace,
            resident,
            &cohort,
            PreparedLexicalSemanticPurpose::ExactEquality,
            1,
        )
        .unwrap()
        {
            PreparedLexicalSemanticWorkspaceProgress::Pending { work_charged } => {
                assert_eq!(work_charged, 1);
                charged += work_charged;
            }
            PreparedLexicalSemanticWorkspaceProgress::NeedCapacity {
                work_charged,
                required_tasks: _,
                required_seen: _,
            } => {
                assert!(work_charged <= 1);
                charged += work_charged;
                capacity_yields += 1;
                let tasks = workspace.pair_tasks.clone();
                let seen = workspace.pair_seen.clone();
                workspace.try_reserve_pending_pair_capacity().unwrap();
                assert_eq!(workspace.pair_tasks, tasks);
                assert_eq!(workspace.pair_seen, seen);
            }
            PreparedLexicalSemanticWorkspaceProgress::Ready {
                work_charged,
                result,
            } => {
                charged += work_charged;
                assert_eq!(result, PreparedLexicalSemanticResult::Equality(true));
                break;
            }
        }
    }
    assert!(capacity_yields > 0);
    assert!(charged <= ARITY * 2 + 6, "one pass charged {charged}");

    let unlike = EtfTerm::List {
        elements: vec![EtfTerm::Nil],
        tail: Box::new(EtfTerm::Nil),
    };
    let unlike_cohort = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&unlike)],
            crate::ModuleLiteralActivationIdentity::new(
                NonZeroU64::new(1).unwrap(),
                NonZeroU64::new(2).unwrap(),
            ),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let pair_input = FreshB5Input {
        young: direct_input(3, DirectStartShape::Boxed),
        old: FreshDirectInput::empty(),
        resident_descriptors: Box::new([]),
        hamt_descriptors: Box::new([]),
        descriptor_capacity: 0,
    };
    let pair_owner = RegionSetOwner::build(&domain.lease, pair_input).unwrap();
    let pair_word = pair_owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    workspace.try_reserve_pair_capacity(1, 0).unwrap();
    assert_eq!(
        resume_activated_equality(
            &pair_owner,
            &mut workspace,
            pair_word,
            &unlike_cohort,
            PreparedLexicalSemanticPurpose::ExactEquality,
            1,
        )
        .unwrap(),
        PreparedLexicalSemanticWorkspaceProgress::Ready {
            work_charged: 1,
            result: PreparedLexicalSemanticResult::Equality(false),
        }
    );

    workspace.try_reserve_pair_capacity(1, 0).unwrap();
    assert!(matches!(
        resume_activated_equality(
            &owner,
            &mut workspace,
            resident,
            &cohort,
            PreparedLexicalSemanticPurpose::ExactEquality,
            1,
        )
        .unwrap(),
        PreparedLexicalSemanticWorkspaceProgress::Pending { work_charged: 1 }
    ));
    owner.advance_scope_epoch_for_test(&domain.lease).unwrap();
    assert_eq!(
        resume_activated_equality(
            &owner,
            &mut workspace,
            resident,
            &cohort,
            PreparedLexicalSemanticPurpose::ExactEquality,
            1,
        ),
        Err(PreparedLexicalSemanticWorkspaceFailure {
            rejection: PreparedLexicalSemanticWorkspaceRejection::PublicationChanged,
            work_charged: 0,
        })
    );
    assert!(!workspace.is_active());
    owner.close();
    pair_owner.close();
}

#[test]
fn map_update_rooted_hash_rejects_role_switch_before_resuming_work() {
    let domain = Domain::new();
    let qualification = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&EtfTerm::Nil)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let capability = qualification.lexical_semantic_capability();
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(big_int(
                    ResidentBigIntSign::Positive,
                    &[0x0123_4567_89ab_cdef, 0xfedc_ba98_7654_3210, 7],
                )),
                Some(big_int(
                    ResidentBigIntSign::Positive,
                    &[0x1111_2222_3333_4444, 0x5555_6666_7777_8888, 9],
                )),
                Some(ResidentDescriptorInput::FlatMap(
                    ResidentFlatMapDescriptor::new(
                        1,
                        FlatMapPhysicalOrder::CanonicalAtBuild,
                        vec![
                            ExecutionWord::small(1).unwrap(),
                            ExecutionWord::small(10).unwrap(),
                        ]
                        .into_boxed_slice(),
                    )
                    .unwrap(),
                )),
                Some(ResidentDescriptorInput::FlatMap(
                    ResidentFlatMapDescriptor::new(
                        1,
                        FlatMapPhysicalOrder::CanonicalAtBuild,
                        vec![
                            ExecutionWord::small(2).unwrap(),
                            ExecutionWord::small(20).unwrap(),
                        ]
                        .into_boxed_slice(),
                    )
                    .unwrap(),
                )),
            ]
            .into_boxed_slice(),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 4,
        },
    )
    .unwrap();
    let roots = [
        external_word(1),
        external_word(2),
        external_word(3),
        external_word(4),
    ];
    let resident_roots = PreparedMapUpdateResidentRootSet::new(&roots, &[]);

    let mut scalar = PreparedMapUpdateCandidateSemanticWorkspace::new();
    assert!(matches!(
        owner
            .start_or_resume_map_update_rooted_hash(
                &domain.lease,
                41,
                0,
                resident_roots,
                &mut scalar,
                &capability,
                1,
            )
            .unwrap(),
        PreparedMapUpdateCandidateSemanticProgress::NeedHashCapacity {
            work_charged: 0,
            ..
        }
    ));
    scalar.try_reserve_pending_hash_capacity().unwrap();
    assert!(matches!(
        owner
            .start_or_resume_map_update_rooted_hash(
                &domain.lease,
                41,
                0,
                resident_roots,
                &mut scalar,
                &capability,
                1,
            )
            .unwrap(),
        PreparedMapUpdateCandidateSemanticProgress::Pending { work_charged: 1 }
    ));
    assert!(matches!(
        scalar.semantic.scalar_cursor,
        Some(PreparedLexicalSemanticScalarCursor::Hash { .. })
    ));
    assert!(matches!(
        owner.start_or_resume_map_update_rooted_hash(
            &domain.lease,
            41,
            1,
            resident_roots,
            &mut scalar,
            &capability,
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

    let mut object = PreparedMapUpdateCandidateSemanticWorkspace::new();
    loop {
        let progress = owner
            .start_or_resume_map_update_rooted_hash(
                &domain.lease,
                42,
                2,
                resident_roots,
                &mut object,
                &capability,
                1,
            )
            .unwrap();
        match progress {
            PreparedMapUpdateCandidateSemanticProgress::Pending { work_charged: 1 } => {
                if matches!(
                    object.semantic.hash_tasks.last(),
                    Some(PreparedLexicalSemanticHashTask::Object { .. })
                ) {
                    break;
                }
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedHashCapacity {
                work_charged: 0,
                ..
            } => object.try_reserve_pending_hash_capacity().unwrap(),
            PreparedMapUpdateCandidateSemanticProgress::NeedResidentIdentityCapacity {
                work_charged: 0,
            } => object
                .try_reserve_pending_resident_identity_capacity()
                .unwrap(),
            other => panic!("rooted object hash returned {other:?}"),
        }
    }
    assert!(matches!(
        owner.start_or_resume_map_update_rooted_hash(
            &domain.lease,
            42,
            3,
            resident_roots,
            &mut object,
            &capability,
            1,
        ),
        Err(PreparedMapUpdateCandidateSemanticFailure {
            rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                PreparedMapUpdateSemanticPlanRejection::RoleMismatch,
            ),
            work_charged: 0,
        })
    ));
    assert!(object.is_clear());
    let immediate_words = [ExecutionWord::small(17).unwrap(), ExecutionWord::nil()];
    let immediate_roots = PreparedMapUpdateResidentRootSet::new(&immediate_words, &[]);
    for (role, word) in immediate_words.into_iter().enumerate() {
        let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
        assert!(
            owner
                .start_or_resume_map_update_rooted_hash(
                    &domain.lease,
                    43,
                    role,
                    immediate_roots,
                    &mut workspace,
                    &capability,
                    0,
                )
                .is_err()
        );
        assert!(workspace.is_clear());
        let expected = owner
            .with_owner_term_ref(word, |term| term.exact_hash().unwrap())
            .unwrap();
        assert!(matches!(owner.start_or_resume_map_update_rooted_hash(
                &domain.lease, 43, role, immediate_roots, &mut workspace, &capability, 1,
            ).unwrap(), PreparedMapUpdateCandidateSemanticProgress::ReadyHash {
                work_charged: 1, hash,
            } if hash == expected));
        assert!(workspace.semantic.is_clear());
        assert_eq!(workspace.semantic.hash_tasks.capacity(), 0);
        assert!(matches!(
            owner.start_or_resume_map_update_rooted_hash(
                &domain.lease,
                43,
                1 - role,
                immediate_roots,
                &mut workspace,
                &capability,
                1,
            ),
            Err(PreparedMapUpdateCandidateSemanticFailure {
                rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                    PreparedMapUpdateSemanticPlanRejection::RoleMismatch,
                ),
                work_charged: 0,
            })
        ));
        assert!(workspace.is_clear());
    }
    owner.close();
}

#[test]
fn map_update_flat_key_order_uses_resident_atom_indices_and_nested_flat_schedule() {
    let domain = Domain::new();
    let qualification = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&EtfTerm::Nil)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let capability = qualification.lexical_semantic_capability();
    let z_name = Atom::from_utf8(b"zz_map_update_flat_key_order").unwrap();
    let a_name = Atom::from_utf8(b"aa_map_update_flat_key_order").unwrap();
    let z = atom_registry::intern_atom(&z_name);
    let a = atom_registry::intern_atom(&a_name);
    assert!(z.index() < a.index());
    assert!(z.atom().as_str() > a.atom().as_str());
    let z_word = ExecutionWord::atom(z.index()).unwrap();
    let a_word = ExecutionWord::atom(a.index()).unwrap();

    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(ResidentDescriptorInput::FlatMap(
                    ResidentFlatMapDescriptor::new(
                        2,
                        FlatMapPhysicalOrder::CanonicalAtBuild,
                        vec![
                            z_word,
                            ExecutionWord::small(9).unwrap(),
                            a_word,
                            ExecutionWord::small(1).unwrap(),
                        ]
                        .into_boxed_slice(),
                    )
                    .unwrap(),
                )),
                Some(ResidentDescriptorInput::FlatMap(
                    ResidentFlatMapDescriptor::new(
                        2,
                        FlatMapPhysicalOrder::CanonicalAtBuild,
                        vec![
                            z_word,
                            ExecutionWord::small(1).unwrap(),
                            a_word,
                            ExecutionWord::small(2).unwrap(),
                        ]
                        .into_boxed_slice(),
                    )
                    .unwrap(),
                )),
            ]
            .into_boxed_slice(),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 2,
        },
    )
    .unwrap();

    assert_eq!(
        owner
            .map_update_source_kind(&domain.lease, external_word(2))
            .unwrap(),
        PreparedMapUpdateSourceKind::Flat,
    );

    let finish = |workspace: &mut PreparedMapUpdateCandidateSemanticWorkspace,
                  roots: &[ExecutionWord],
                  left_role: usize,
                  right_role: usize| {
        loop {
            match owner
                .start_or_resume_map_update_semantic_pair(
                    &domain.lease,
                    51,
                    workspace,
                    PreparedMapUpdateResidentRootSet::new(roots, &[]),
                    &capability,
                    PreparedLexicalSemanticPurpose::FlatMapKeyOrder,
                    PreparedLexicalSemanticOperandRef::Resident(roots[left_role]),
                    Some(left_role),
                    None,
                    PreparedLexicalSemanticOperandRef::Resident(roots[right_role]),
                    Some(right_role),
                    None,
                    1,
                )
                .unwrap()
            {
                PreparedMapUpdateCandidateSemanticProgress::Pending { work_charged: 1 } => {}
                PreparedMapUpdateCandidateSemanticProgress::NeedPairCapacity {
                    work_charged: 0,
                    ..
                } => workspace.try_reserve_pending_pair_capacity().unwrap(),
                PreparedMapUpdateCandidateSemanticProgress::NeedResidentIdentityCapacity {
                    work_charged: 0,
                } => workspace
                    .try_reserve_pending_resident_identity_capacity()
                    .unwrap(),
                PreparedMapUpdateCandidateSemanticProgress::ReadyOrder {
                    work_charged: 1,
                    order,
                } => break order,
                other => panic!("resident Flat key order returned {other:?}"),
            }
        }
    };

    let immediate_roots = [z_word, a_word];
    let mut immediate = PreparedMapUpdateCandidateSemanticWorkspace::new();
    immediate.semantic.try_reserve_pair_capacity(1, 0).unwrap();
    assert_eq!(
        finish(&mut immediate, &immediate_roots, 0, 1),
        core::cmp::Ordering::Less,
        "direct resident atoms follow runtime registry order"
    );
    assert!(immediate.is_clear());

    let flat_roots = [external_word(1), external_word(2)];
    let mut nested = PreparedMapUpdateCandidateSemanticWorkspace::new();
    nested.semantic.try_reserve_pair_capacity(1, 0).unwrap();
    assert_eq!(
        finish(&mut nested, &flat_roots, 0, 1),
        core::cmp::Ordering::Greater,
        "nested resident Flat maps compare values in their stored loader-key order"
    );
    let long_prefix = "tuple_order_shared_prefix_".repeat(6);
    let long_left = Atom::from_utf8(format!("{long_prefix}a").as_bytes()).unwrap();
    let long_right = Atom::from_utf8(format!("{long_prefix}z").as_bytes()).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let one = builder.small(1)?;
        let two = builder.small(2)?;
        let nine = builder.small(9)?;
        let zero = builder.small(0)?;
        let nil = builder.nil()?;
        let a = builder.atom(a_name.clone())?;
        let z = builder.atom(z_name.clone())?;
        let long_a = builder.atom(long_left.clone())?;
        let long_z = builder.atom(long_right.clone())?;
        let arity_left = builder.tuple(&[nine])?;
        let arity_right = builder.tuple(&[zero, zero])?;
        let fields_left = builder.tuple(&[one, a, nil])?;
        let fields_right = builder.tuple(&[one, z, nil])?;
        let fields_equal = builder.tuple(&[one, a, nil])?;
        let long_left = builder.tuple(&[long_a])?;
        let long_right = builder.tuple(&[long_z])?;
        let child_left = builder.tuple(&[one])?;
        let child_right = builder.tuple(&[two])?;
        let nested_left = builder.tuple(&[child_left])?;
        let nested_right = builder.tuple(&[child_right])?;
        let float_left = builder.float(1.5)?;
        let float_right = builder.float(2.5)?;
        let float_tuple_left = builder.tuple(&[float_left])?;
        let float_tuple_right = builder.tuple(&[float_right])?;
        let stored_map = builder.canonical_map(
            &[(fields_right, one)],
            CanonicalMapBuildBudget::new(1, 1, 100_000, MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES),
        )?;
        let output = builder.tuple(&[
            arity_left,
            arity_right,
            fields_left,
            fields_right,
            long_left,
            long_right,
            nested_left,
            nested_right,
            fields_equal,
            stored_map,
            float_tuple_left,
            float_tuple_right,
        ])?;
        builder.select_result(output)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let mut tuple_owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let commit = tuple_owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap();
    let tuple_roots = tuple_owner
        .with_term_ref(&domain.lease, commit.exported_root, |term| {
            (0..12)
                .map(|index| term.tuple_element_word(index).unwrap().unwrap())
                .collect::<Vec<_>>()
        })
        .unwrap();
    for budget in [64, 1, 8] {
        for (left, right, expected, compound) in [
            (0, 1, core::cmp::Ordering::Less, false),
            (2, 3, core::cmp::Ordering::Less, false),
            (2, 8, core::cmp::Ordering::Equal, false),
            (4, 5, core::cmp::Ordering::Less, false),
            (6, 7, core::cmp::Ordering::Less, true),
        ] {
            if budget == 8 && left != 4 {
                continue;
            }
            let mut roots = tuple_roots.clone();
            let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
            #[cfg(feature = "test-observability")]
            let observed_before = crate::storage_access_observation::snapshot();
            let result = try_finish_map_update_semantic_pair_for_test(
                &tuple_owner,
                &domain.lease,
                &capability,
                52,
                &mut workspace,
                &mut roots,
                PreparedLexicalSemanticPurpose::FlatMapKeyOrder,
                left,
                right,
                None,
                budget,
            )
            .unwrap();
            assert_eq!(result, PreparedLexicalSemanticResult::Ordering(expected));
            #[cfg(feature = "test-observability")]
            if compound {
                let observed_after = crate::storage_access_observation::snapshot();
                assert!(
                    observed_after.semantic_child_root_admissions
                        > observed_before.semantic_child_root_admissions,
                    "the retained map-order consumer positively exercises child-root hooks"
                );
                assert!(
                    observed_after.semantic_seen_insertions
                        > observed_before.semantic_seen_insertions,
                    "the retained map-order consumer positively exercises visit hooks"
                );
            }
            if compound {
                assert!(
                    roots.len() > tuple_roots.len(),
                    "retained traversal admits tuple descendants: budget={budget}, pair=({left},{right})"
                );
            } else {
                assert_eq!(
                    roots.len(),
                    tuple_roots.len(),
                    "immediate tuple fields keep roots local"
                );
            }
        }
    }
    // The same scoped tuple discharge serves arithmetic comparison.
    // Unsupported nested objects and floats still enter the original
    // rooted traversal. Floats remain scoped scalars there; nested
    // objects require their exact descendant roots.
    for budget in [64, 1, 8] {
        for (left, right, expected, compound) in [
            (0, 1, core::cmp::Ordering::Less, false),
            (2, 3, core::cmp::Ordering::Less, false),
            (2, 8, core::cmp::Ordering::Equal, false),
            (4, 5, core::cmp::Ordering::Less, false),
            (6, 7, core::cmp::Ordering::Less, true),
            (10, 11, core::cmp::Ordering::Less, false),
        ] {
            let mut roots = tuple_roots.clone();
            let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
            let result = try_finish_map_update_semantic_pair_for_test(
                &tuple_owner,
                &domain.lease,
                &capability,
                55,
                &mut workspace,
                &mut roots,
                PreparedLexicalSemanticPurpose::ArithmeticOrder,
                left,
                right,
                None,
                budget,
            )
            .unwrap();
            assert_eq!(result, PreparedLexicalSemanticResult::Ordering(expected));
            assert!(workspace.semantic.is_clear());
            // The enclosing caller owns publication and identity caches.
            workspace.clear();
            assert!(workspace.is_clear());
            if compound {
                assert!(
                    roots.len() > tuple_roots.len(),
                    "arithmetic fallback retains exact descendant roots: budget={budget}, pair=({left},{right})"
                );
            } else {
                assert_eq!(
                    roots.len(),
                    tuple_roots.len(),
                    "arithmetic scalar fields stay inside the original loan"
                );
            }
        }
    }
    let mut direct = PreparedMapUpdateCandidateSemanticWorkspace::new();
    match tuple_owner
        .prepare_map_update_flat_key_order(
            &domain.lease,
            53,
            9,
            0,
            2,
            PreparedMapUpdateResidentRootSet::new(&tuple_roots, &[]),
            &capability,
            &mut direct,
            64,
        )
        .unwrap()
    {
        PreparedMapUpdateCandidateSemanticProgress::ReadyOrder {
            order,
            work_charged,
        } => {
            assert_eq!(order, core::cmp::Ordering::Less);
            assert!(work_charged <= 64);
        }
        other => panic!("fitting scoped candidate order returned {other:?}"),
    }
    assert!(direct.is_clear());
    assert_eq!(tuple_roots.len(), 12);

    let mut fallback = PreparedMapUpdateCandidateSemanticWorkspace::new();
    let need = match tuple_owner
        .prepare_map_update_flat_key_order(
            &domain.lease,
            53,
            9,
            0,
            2,
            PreparedMapUpdateResidentRootSet::new(&tuple_roots, &[]),
            &capability,
            &mut fallback,
            1,
        )
        .unwrap()
    {
        PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRoot {
            need,
            work_charged,
        } => {
            assert!(work_charged <= 1);
            need
        }
        other => panic!("small scoped candidate budget returned {other:?}"),
    };
    assert_eq!(need.source_role(), 9);
    assert!(matches!(
        need.locus,
        PreparedMapUpdateResidentSemanticRootLocus::FlatEntry {
            parent_role: 9,
            pair: 0,
            pair_count: 1,
        }
    ));
    let rejection = tuple_owner
        .prepare_map_update_flat_key_order(
            &domain.lease,
            53,
            9,
            0,
            2,
            PreparedMapUpdateResidentRootSet::new(&tuple_roots, &[]),
            &capability,
            &mut fallback,
            64,
        )
        .unwrap_err();
    assert!(matches!(
        rejection.rejection,
        PreparedMapUpdateCandidateSemanticRejection::Plan(
            PreparedMapUpdateSemanticPlanRejection::Candidate
        )
    ));
    assert!(fallback.expects_resident_semantic_root(&need));
    let mut candidate = ExecutionWord::nil();
    tuple_owner
        .fulfill_lexical_map_update_resident_semantic_root(
            &domain.lease,
            &capability,
            tuple_roots[9],
            53,
            9,
            &need,
            &mut candidate,
        )
        .unwrap();
    let mut roots = tuple_roots.clone();
    let candidate_role = roots.len();
    roots.push(candidate);
    fallback.accept_flat_point_candidate_root(&need).unwrap();
    assert_eq!(
        try_finish_map_update_semantic_pair_for_test(
            &tuple_owner,
            &domain.lease,
            &capability,
            53,
            &mut fallback,
            &mut roots,
            PreparedLexicalSemanticPurpose::FlatMapKeyOrder,
            2,
            candidate_role,
            None,
            1,
        )
        .unwrap(),
        PreparedLexicalSemanticResult::Ordering(core::cmp::Ordering::Less)
    );
    let scalar_roots = vec![
        ExecutionWord::atom(atom_registry::intern_atom(&long_left).index()).unwrap(),
        ExecutionWord::atom(atom_registry::intern_atom(&long_right).index()).unwrap(),
    ];
    for budget in [64, 1] {
        let mut roots = scalar_roots.clone();
        let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
        assert_eq!(
            try_finish_map_update_semantic_pair_for_test(
                &tuple_owner,
                &domain.lease,
                &capability,
                54,
                &mut workspace,
                &mut roots,
                PreparedLexicalSemanticPurpose::TotalOrder,
                0,
                1,
                None,
                budget,
            )
            .unwrap(),
            PreparedLexicalSemanticResult::Ordering(core::cmp::Ordering::Less)
        );
        assert_eq!(
            roots, scalar_roots,
            "scalar ordering admits no descendant roots"
        );
    }
    tuple_owner.close();
    owner.close();
}

#[test]
fn lexical_hybrid_snapshot_crosses_same_vm_term_domains_and_collection() {
    let domain = Domain::new();
    let foreign = Domain::new_term_domain_in(domain.vm.clone());
    let cross_vm = Domain::new();
    let qualification = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&EtfTerm::Nil)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let capability = qualification.lexical_semantic_capability();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let store = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(domain.vm.clone(), Vec::new()).unwrap(),
    );
    let mut owner = RegionSetOwner::build(&domain.lease, hamt_only_input(&store, 1, 1)).unwrap();
    let mut map = external_word(1);
    for number in 1..=3 {
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let structural = proof.structural_fragment_segment(
            segment,
            WordCount::new(4).unwrap(),
            vec![
                proof.fragment_header(ObjectKind::Tuple, 1).unwrap(),
                proof.fragment_local(
                    crate::FragmentReferenceKind::Boxed,
                    segment,
                    WordOffset::new(2).unwrap(),
                ),
                proof.fragment_header(ObjectKind::Tuple, 1).unwrap(),
                proof.fragment_small(number).unwrap(),
            ],
            vec![
                proof
                    .fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Tuple),
                proof
                    .fragment_object_start(WordOffset::new(2).unwrap(), FragmentObjectShape::Tuple),
            ],
        );
        let root = proof.fragment_root_location(
            FragmentRootShape::Boxed,
            segment,
            WordOffset::new(0).unwrap(),
        );
        let (storage, _) = proof
            .fragment_storage_seal_candidate(vec![structural], vec![root])
            .seal()
            .unwrap()
            .into_parts();
        let shared = fragments
            .fragment_domain
            .begin_local(
                storage,
                fragments.fragment_domain.empty_local_manifest().unwrap(),
            )
            .unwrap()
            .seal()
            .unwrap()
            .into_shared()
            .unwrap();
        let group = shared.publish_roots().unwrap();
        let frozen_key = PersistentRoot::from_fragment_group(group, 0).unwrap();
        let hash = store.map_update_hash_for_test(&frozen_key).unwrap();
        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let element = builder.small(number)?;
            let inner = builder.tuple(&[element])?;
            let tuple = builder.tuple(&[inner])?;
            builder.select_result(tuple)
        })
        .unwrap()
        .prepare_same_vm_process_term_build(
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([])).unwrap(),
        )
        .unwrap();
        let built = owner
            .install_prepared_term_build(
                &domain.lease,
                Box::new([map]),
                RegionSetFragmentInstallVHeapBase::default(),
                plan,
            )
            .unwrap();
        if let Some(rewritten) = built.rewritten_existing_roots.as_ref() {
            map = rewritten[0];
        }
        let key = built.exported_root;
        let value = ExecutionWord::small(number * 10).unwrap();
        let receipt = owner
            .prepare_map_update_point_receipt(
                &domain.lease,
                78,
                0,
                map,
                1,
                key,
                2,
                value,
                hash,
                PreparedMapUpdatePointRoute::Missing { insertion: 0 },
            )
            .unwrap();
        let RegionSetMapUpdatePointCommit::Changed {
            rewritten_existing_roots,
            result_root_ordinal,
            ..
        } = owner
            .install_prepared_map_update_point(
                &domain.lease,
                78,
                Box::new([map, key, value]),
                receipt,
            )
            .unwrap()
        else {
            panic!("the new tuple key publishes a resident overlay")
        };
        map = rewritten_existing_roots[result_root_ordinal];
    }
    let key_number = |owner: &RegionSetOwner, key: ExecutionWord| {
        let DecodedExecutionWord::Direct(key) = key.decode().unwrap() else {
            panic!("the admitted tuple key must remain direct");
        };
        let source = LiveB5Source::open_region_set_detach(owner).unwrap();
        let (space, start, _) = source
            .direct_coordinate(key, RelocationWordLocation::Root(0))
            .unwrap();
        let DecodedExecutionWord::Direct(inner) = source
            .word(space, start + 1)
            .unwrap()
            .decode_execution()
            .unwrap()
            .decode()
            .unwrap()
        else {
            panic!("the outer tuple must retain its compound child")
        };
        let (space, start, _) = source
            .direct_coordinate(inner, RelocationWordLocation::Root(0))
            .unwrap();
        source
            .word(space, start + 1)
            .unwrap()
            .decode_execution()
            .unwrap()
            .decode()
            .unwrap()
    };
    let mut cross_vm_workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
    cross_vm_workspace.receipt_update_generation = Some(79);
    cross_vm_workspace.receipt_source =
        Some(PreparedMapUpdateSemanticReceiptSource::ResidentRole(0));
    assert!(matches!(
        owner.start_or_resume_resident_map_snapshot(
            &cross_vm.lease,
            79,
            &mut cross_vm_workspace,
            PreparedMapUpdateResidentRootSet::new(&[map], &[]),
            &capability,
            0,
            0,
            RegionSetPersistentMapSnapshotDirection::Forward,
            RegionSetPersistentMapSnapshotRole::Association,
            PreparedResidentMapSnapshotOrder::ExactKey,
            0,
        ),
        Err(PreparedMapUpdateCandidateSemanticFailure {
            rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                PreparedMapUpdateSemanticPlanRejection::TermDomain(
                    TermDomainClockRejection::DomainMismatch
                )
            ),
            work_charged: 0,
        })
    ));
    assert_eq!(
        cross_vm_workspace.receipt_update_generation,
        Some(79),
        "cross-VM rejection precedes workspace clearing"
    );
    assert_eq!(
        cross_vm_workspace.receipt_source,
        Some(PreparedMapUpdateSemanticReceiptSource::ResidentRole(0)),
        "cross-VM rejection leaves the retained receipt exact"
    );
    let mut stale_roots = vec![map];
    let mut stale_workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
    let mut stale_rejected_bind = false;
    let mut skip_stale_collection = true;
    assert!(matches!(
        finish_resident_snapshot_entry_for_test(
            &mut owner,
            &foreign.lease,
            &capability,
            80,
            &mut stale_workspace,
            &mut stale_roots,
            0,
            RegionSetPersistentMapSnapshotDirection::Forward,
            RegionSetPersistentMapSnapshotRole::Association,
            PreparedResidentMapSnapshotOrder::ExactKey,
            &mut stale_rejected_bind,
            &mut skip_stale_collection,
        ),
        PreparedResidentMapSnapshotProgress::Ready { .. }
    ));
    owner.advance_scope_epoch_for_test(&domain.lease).unwrap();
    assert!(matches!(
        owner.start_or_resume_resident_map_snapshot(
            &foreign.lease,
            80,
            &mut stale_workspace,
            PreparedMapUpdateResidentRootSet::new(&stale_roots, &[]),
            &capability,
            0,
            1,
            RegionSetPersistentMapSnapshotDirection::Forward,
            RegionSetPersistentMapSnapshotRole::Association,
            PreparedResidentMapSnapshotOrder::ExactKey,
            1,
        ),
        Err(PreparedMapUpdateCandidateSemanticFailure {
            rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                PreparedMapUpdateSemanticPlanRejection::SourceChanged
            ),
            work_charged: 0,
        })
    ));

    let mut roots = vec![map];
    let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
    let mut collected_pending_need = false;
    let mut observed_nested_source = false;
    let mut observed = Vec::new();
    for position in 0..3 {
        let entry = loop {
            let progress = owner
                .start_or_resume_resident_map_snapshot(
                    &foreign.lease,
                    81,
                    &mut workspace,
                    PreparedMapUpdateResidentRootSet::new(&roots, &[]),
                    &capability,
                    0,
                    position,
                    RegionSetPersistentMapSnapshotDirection::Forward,
                    RegionSetPersistentMapSnapshotRole::Association,
                    PreparedResidentMapSnapshotOrder::ExactKey,
                    1,
                )
                .unwrap();
            match progress {
                PreparedResidentMapSnapshotProgress::Pending { work_charged: 1 } => {}
                PreparedResidentMapSnapshotProgress::NeedPairCapacity {
                    work_charged: 0, ..
                } => workspace.try_reserve_pending_pair_capacity().unwrap(),
                PreparedResidentMapSnapshotProgress::NeedBindingCapacity {
                    work_charged: 0,
                    ..
                } => workspace.try_reserve_pending_binding_capacity().unwrap(),
                PreparedResidentMapSnapshotProgress::NeedScheduleCapacity { work_charged: 0 } => {
                    workspace
                        .try_reserve_pending_hybrid_schedule_capacity()
                        .unwrap()
                }
                PreparedResidentMapSnapshotProgress::NeedResidentIdentityCapacity {
                    work_charged: 0,
                } => workspace
                    .try_reserve_pending_resident_identity_capacity()
                    .unwrap(),
                PreparedResidentMapSnapshotProgress::NeedResidentSemanticRoot {
                    work_charged: 0,
                    need,
                } => {
                    observed_nested_source |= need.source_role() > 0;
                    if !collected_pending_need && need.source_role() > 0 {
                        owner
                            .compact_stopped_roots(
                                &domain.lease,
                                RegionSetCollectionKind::Full,
                                &mut roots,
                            )
                            .unwrap();
                        owner
                            .refresh_lexical_map_update_candidate_semantics_after_collection(
                                &foreign.lease,
                                &capability,
                                81,
                                &mut workspace,
                                &roots,
                                &[],
                            )
                            .unwrap();
                        assert!(workspace.expects_resident_semantic_root(&need));
                        collected_pending_need = true;
                    }
                    let mut child = ExecutionWord::nil();
                    owner
                        .fulfill_lexical_map_update_resident_semantic_root(
                            &foreign.lease,
                            &capability,
                            roots[need.source_role()],
                            81,
                            need.source_role(),
                            &need,
                            &mut child,
                        )
                        .unwrap();
                    let child_role = roots.len();
                    roots.push(child);
                    workspace
                        .bind_resident_semantic_root(&need, child_role)
                        .unwrap();
                }
                PreparedResidentMapSnapshotProgress::RetireDuplicateResidentRoot {
                    work_charged: 0,
                    duplicate_role,
                    canonical_role,
                } => {
                    assert_eq!(duplicate_role + 1, roots.len());
                    assert!(canonical_role < duplicate_role);
                    roots.pop();
                }
                PreparedResidentMapSnapshotProgress::Ready {
                    work_charged: 0,
                    entry,
                    has_more,
                } => {
                    assert_eq!(has_more, position < 2);
                    break entry;
                }
                progress => panic!("hybrid snapshot returned {progress:?}"),
            }
        };
        assert_eq!(entry.base_checkpoint(), None);
        let key = key_number(&owner, roots[entry.key_role().unwrap()]);
        let value = roots[entry.value_role().unwrap()].decode().unwrap();
        observed.push((key, value));
        if position < 2 {
            owner.advance_scope_epoch_for_test(&domain.lease).unwrap();
            owner
                .refresh_lexical_map_update_candidate_semantics_after_collection(
                    &foreign.lease,
                    &capability,
                    81,
                    &mut workspace,
                    &roots,
                    &[],
                )
                .unwrap();
        }
    }
    assert_eq!(
        observed,
        vec![
            (
                DecodedExecutionWord::Small(1),
                DecodedExecutionWord::Small(10)
            ),
            (
                DecodedExecutionWord::Small(2),
                DecodedExecutionWord::Small(20)
            ),
            (
                DecodedExecutionWord::Small(3),
                DecodedExecutionWord::Small(30)
            ),
        ]
    );
    assert!(matches!(
        owner
            .start_or_resume_resident_map_snapshot(
                &foreign.lease,
                81,
                &mut workspace,
                PreparedMapUpdateResidentRootSet::new(&roots, &[]),
                &capability,
                0,
                3,
                RegionSetPersistentMapSnapshotDirection::Forward,
                RegionSetPersistentMapSnapshotRole::Association,
                PreparedResidentMapSnapshotOrder::ExactKey,
                1,
            )
            .unwrap(),
        PreparedResidentMapSnapshotProgress::End { work_charged: 0 }
    ));
    assert!(collected_pending_need);
    assert!(
        observed_nested_source,
        "nested keys must request a descendant of an admitted role"
    );

    let mut representation_roots = vec![roots[0]];
    let mut representation = PreparedMapUpdateCandidateSemanticWorkspace::new();
    let mut rejected_bind = false;
    let mut skip_hybrid_collection = true;
    let PreparedResidentMapSnapshotProgress::Ready {
        entry,
        has_more: true,
        ..
    } = finish_resident_snapshot_entry_for_test(
        &mut owner,
        &domain.lease,
        &capability,
        82,
        &mut representation,
        &mut representation_roots,
        0,
        RegionSetPersistentMapSnapshotDirection::Reverse,
        RegionSetPersistentMapSnapshotRole::Key,
        PreparedResidentMapSnapshotOrder::Representation,
        &mut rejected_bind,
        &mut skip_hybrid_collection,
    )
    else {
        panic!("the reverse representation snapshot must expose a resident overlay key")
    };
    assert_eq!(entry.base_checkpoint(), None);
    assert_eq!(entry.value_role(), None);
    assert!(matches!(
        key_number(&owner, representation_roots[entry.key_role().unwrap()]),
        DecodedExecutionWord::Small(1..=3)
    ));

    owner.close();
}

#[test]
fn resident_snapshot_sees_base_pruned_overlay_in_representation_and_exact_order() {
    let domain = Domain::new();
    let qualification = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&EtfTerm::Nil)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let capability = qualification.lexical_semantic_capability();
    let store = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domain.vm.clone(),
            vec![(persistent_small(2), persistent_small(20))],
        )
        .unwrap(),
    );
    let overlay_hash = store
        .map_update_hash_for_test(&persistent_small(1))
        .unwrap();
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![Some(ResidentDescriptorInput::MapOrigin(
                ResidentMapOriginDescriptor::new([
                    ExecutionWord::small(1).unwrap(),
                    ExecutionWord::small(99).unwrap(),
                ]),
            ))]
            .into_boxed_slice(),
            hamt_descriptors: vec![hybrid_hamt_descriptor_for_store_origin_hash(
                store,
                1,
                1,
                overlay_hash,
            )]
            .into_boxed_slice(),
            descriptor_capacity: 2,
        },
    )
    .unwrap();

    let mut run = |order| {
        let mut roots = vec![external_word(2)];
        let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
        let mut rejected_bind = false;
        let mut collected_pending_need = order != PreparedResidentMapSnapshotOrder::Representation;
        let mut entries = Vec::new();
        for position in 0..2 {
            let progress = finish_resident_snapshot_entry_for_test(
                &mut owner,
                &domain.lease,
                &capability,
                71,
                &mut workspace,
                &mut roots,
                position,
                RegionSetPersistentMapSnapshotDirection::Forward,
                RegionSetPersistentMapSnapshotRole::Association,
                order,
                &mut rejected_bind,
                &mut collected_pending_need,
            );
            let PreparedResidentMapSnapshotProgress::Ready {
                entry, has_more, ..
            } = progress
            else {
                panic!("snapshot ended before its witnessed length")
            };
            assert_eq!(has_more, position == 0);
            entries.push(entry);
        }
        assert!(matches!(
            finish_resident_snapshot_entry_for_test(
                &mut owner,
                &domain.lease,
                &capability,
                71,
                &mut workspace,
                &mut roots,
                2,
                RegionSetPersistentMapSnapshotDirection::Forward,
                RegionSetPersistentMapSnapshotRole::Association,
                order,
                &mut rejected_bind,
                &mut collected_pending_need,
            ),
            PreparedResidentMapSnapshotProgress::End { .. }
        ));
        (entries, roots, rejected_bind, collected_pending_need)
    };

    let (representation, representation_roots, rejected_bind, collected_pending_need) =
        run(PreparedResidentMapSnapshotOrder::Representation);
    assert!(
        rejected_bind,
        "task-free snapshot needs reject stale binding"
    );
    assert!(
        collected_pending_need,
        "a precollection SnapshotEntry need must fulfill after refresh"
    );
    assert!(matches!(
        representation[0].checkpoint,
        Some(PreparedMapUpdateHybridEntryCheckpoint::Base(_))
    ));
    assert!(matches!(
        representation[1].checkpoint,
        Some(PreparedMapUpdateHybridEntryCheckpoint::Overlay(_))
    ));
    assert_eq!(
        representation_roots[representation[1].key_role.unwrap()].decode(),
        Ok(DecodedExecutionWord::Small(1))
    );
    assert_eq!(
        representation_roots[representation[1].value_role.unwrap()].decode(),
        Ok(DecodedExecutionWord::Small(99))
    );

    let (ordered, ordered_roots, _, _) = run(PreparedResidentMapSnapshotOrder::ExactKey);
    assert!(matches!(
        ordered[0].checkpoint,
        Some(PreparedMapUpdateHybridEntryCheckpoint::Overlay(_))
    ));
    assert_eq!(
        ordered_roots[ordered[0].key_role.unwrap()].decode(),
        Ok(DecodedExecutionWord::Small(1))
    );
    assert!(matches!(
        ordered[1].checkpoint,
        Some(PreparedMapUpdateHybridEntryCheckpoint::Base(_))
    ));
    owner.close();
}

#[test]
fn resident_snapshot_collapses_duplicate_overlay_roles_without_owner_escape() {
    let domain = Domain::new();
    let qualification = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&EtfTerm::Nil)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let capability = qualification.lexical_semantic_capability();
    let store = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domain.vm.clone(),
            vec![(persistent_small(2), persistent_small(20))],
        )
        .unwrap(),
    );
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(ResidentDescriptorInput::MapOrigin(
                    ResidentMapOriginDescriptor::new([external_word(2), external_word(2)]),
                )),
                Some(ResidentDescriptorInput::FlatMap(
                    ResidentFlatMapDescriptor::new(
                        1,
                        FlatMapPhysicalOrder::CanonicalAtBuild,
                        vec![
                            ExecutionWord::small(7).unwrap(),
                            ExecutionWord::small(70).unwrap(),
                        ]
                        .into_boxed_slice(),
                    )
                    .unwrap(),
                )),
            ]
            .into_boxed_slice(),
            hamt_descriptors: vec![hybrid_hamt_descriptor_for_store_origin_hash(
                store, 2, 1, 17,
            )]
            .into_boxed_slice(),
            descriptor_capacity: 3,
        },
    )
    .unwrap();
    let mut roots = vec![external_word(3)];
    let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
    let mut rejected_bind = false;
    let mut collected_pending_need = true;
    let first = finish_resident_snapshot_entry_for_test(
        &mut owner,
        &domain.lease,
        &capability,
        72,
        &mut workspace,
        &mut roots,
        1,
        RegionSetPersistentMapSnapshotDirection::Forward,
        RegionSetPersistentMapSnapshotRole::Association,
        PreparedResidentMapSnapshotOrder::Representation,
        &mut rejected_bind,
        &mut collected_pending_need,
    );
    let PreparedResidentMapSnapshotProgress::Ready { entry, .. } = first else {
        panic!("the overlay entry must be visible")
    };
    assert_eq!(entry.key_role, entry.value_role);
    assert_eq!(
        roots.len(),
        2,
        "the duplicate tail role was retired exactly"
    );
    assert!(workspace.pending_resident_root.is_none());
    assert!(workspace.pending_resident_role.is_none());
    owner.close();
}

#[test]
fn resident_snapshot_orders_a_detached_store_without_overlay_state() {
    let domain = Domain::new();
    let qualification = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&EtfTerm::Nil)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let capability = qualification.lexical_semantic_capability();
    let store = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domain.vm.clone(),
            vec![
                (persistent_small(2), persistent_small(20)),
                (persistent_small(1), persistent_small(10)),
            ],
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
    let mut roots = vec![external_word(1)];
    let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
    let mut rejected_bind = false;
    let mut collected_pending_need = true;
    for position in 0..2 {
        let PreparedResidentMapSnapshotProgress::Ready { entry, .. } =
            finish_resident_snapshot_entry_for_test(
                &mut owner,
                &domain.lease,
                &capability,
                73,
                &mut workspace,
                &mut roots,
                position,
                RegionSetPersistentMapSnapshotDirection::Forward,
                RegionSetPersistentMapSnapshotRole::Association,
                PreparedResidentMapSnapshotOrder::ExactKey,
                &mut rejected_bind,
                &mut collected_pending_need,
            )
        else {
            panic!("the detached Store schedule must expose both entries")
        };
        assert!(matches!(
            entry.checkpoint,
            Some(PreparedMapUpdateHybridEntryCheckpoint::Base(_))
        ));
        assert_eq!(entry.key_role, None);
        assert_eq!(entry.value_role, None);
    }
    assert!(!rejected_bind);
    assert!(matches!(
        workspace.map_schedules[0].hybrid().unwrap().version.overlay,
        PreparedMapUpdateHybridOverlayVersion::Detached
    ));
    owner.close();
}

#[test]
fn nested_store_owned_fragment_seal_is_bounded_and_retains_exact_store() {
    let domain = Domain::new();
    let foreign = Domain::new();
    let store = persistent_store(&domain);
    let probe = Arc::downgrade(&store);
    let edge = PersistentNestedStoreEdge::from_shared(Arc::clone(&store));
    assert!(seal_nested_store_owned_fragment(&foreign.lease, &edge).is_err());
    let (fragment, report) = seal_nested_store_owned_fragment(&domain.lease, &edge).unwrap();
    assert_eq!(report.published_words_scanned, 3);
    assert_eq!(report.objects_indexed, 1);
    assert_eq!(report.roots_checked, 1);
    let many = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domain.vm.clone(),
            (0..64)
                .map(|value| (persistent_small(value), persistent_small(value + 100)))
                .collect(),
        )
        .unwrap(),
    );
    let many_edge = PersistentNestedStoreEdge::from_shared(many);
    let (many_fragment, many_report) =
        seal_nested_store_owned_fragment(&domain.lease, &many_edge).unwrap();
    assert_eq!(
        many_report.published_words_scanned,
        report.published_words_scanned
    );
    assert_eq!(many_report.objects_indexed, report.objects_indexed);
    assert_eq!(many_report.roots_checked, report.roots_checked);
    drop(many_fragment);
    drop(many_edge);
    drop(edge);
    drop(store);
    assert!(probe.upgrade().is_some());
    let owned = fragment
        .into_detached_root(0)
        .unwrap()
        .into_owned()
        .unwrap();
    assert!(probe.upgrade().is_some());
    drop(owned);
    assert!(probe.upgrade().is_none());
}

#[test]
fn bounded_fragment_detach_materializes_hybrid_overlay_before_sealing() {
    let domain = Domain::new();
    let base = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domain.vm.clone(),
            vec![(persistent_small(2), persistent_small(20))],
        )
        .unwrap(),
    );
    let overlay_hash = base.map_update_hash_for_test(&persistent_small(1)).unwrap();
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![Some(ResidentDescriptorInput::MapOrigin(
                ResidentMapOriginDescriptor::new([
                    ExecutionWord::small(1).unwrap(),
                    ExecutionWord::small(99).unwrap(),
                ]),
            ))]
            .into_boxed_slice(),
            hamt_descriptors: vec![hybrid_hamt_descriptor_for_store_origin_hash(
                base,
                1,
                1,
                overlay_hash,
            )]
            .into_boxed_slice(),
            descriptor_capacity: 2,
        },
    )
    .unwrap();
    let root = external_word(2);
    let synchronous = owner
        .detach_fragment_root_batch(&domain.lease, &[root])
        .unwrap();
    assert_eq!(synchronous.report.exported_roots, 1);
    let mut synchronous_receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let synchronous_installed = synchronous_receiver
        .install_fragment_root_batch(
            &domain.lease,
            Box::new([]),
            synchronous.fragment,
            1,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    assert_eq!(
        resident_map_pairs(
            &synchronous_receiver,
            synchronous_installed.exported_roots[0]
        ),
        vec![
            (
                ExecutionWord::small(1).unwrap(),
                ExecutionWord::small(99).unwrap()
            ),
            (
                ExecutionWord::small(2).unwrap(),
                ExecutionWord::small(20).unwrap()
            ),
        ]
    );
    synchronous_receiver.close();

    let mut session = owner
        .start_fragment_root_batch_detach(&domain.lease, vec![root])
        .unwrap();
    finish_fragment_detach_session_for_test(&mut owner, &domain.lease, &mut session);
    assert_eq!(session.hybrid.replacements.len(), 1);
    assert_eq!(
        detached_store_small_pairs(&session.hybrid.replacements[0].store),
        vec![(1, 99), (2, 20)],
        "the complete Hybrid is materialized before sealing"
    );
    let detached = owner
        .finish_fragment_root_batch_detach(&domain.lease, session)
        .unwrap();
    assert_eq!(
        detached.report.exported_roots, 1,
        "only the final map root is published"
    );

    let mut receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let installed = receiver
        .install_fragment_root_batch(
            &domain.lease,
            Box::new([]),
            detached.fragment,
            1,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    assert_eq!(
        resident_map_pairs(&receiver, installed.exported_roots[0]),
        vec![
            (
                ExecutionWord::small(1).unwrap(),
                ExecutionWord::small(99).unwrap()
            ),
            (
                ExecutionWord::small(2).unwrap(),
                ExecutionWord::small(20).unwrap()
            ),
        ]
    );
    receiver.close();
    owner.close();
}

#[test]
fn bounded_fragment_detach_retains_needs_across_refusal_gc_and_put_retry() {
    let domain = Domain::new();
    let base = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domain.vm.clone(),
            vec![(persistent_small(2), persistent_small(20))],
        )
        .unwrap(),
    );
    let overlay_hash = base.map_update_hash_for_test(&persistent_small(1)).unwrap();
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(big_int(ResidentBigIntSign::Positive, &[99, 1])),
                Some(ResidentDescriptorInput::MapOrigin(
                    ResidentMapOriginDescriptor::new([
                        ExecutionWord::small(1).unwrap(),
                        external_word(1),
                    ]),
                )),
            ]
            .into_boxed_slice(),
            hamt_descriptors: vec![hybrid_hamt_descriptor_for_store_origin_hash(
                base,
                2,
                2,
                overlay_hash,
            )]
            .into_boxed_slice(),
            descriptor_capacity: 3,
        },
    )
    .unwrap();
    let root = external_word(3);
    let mut session = owner
        .start_fragment_root_batch_detach(&domain.lease, vec![root])
        .unwrap();
    let mut refused_capacity = false;
    let mut collected_need = false;
    let mut collected_entry = false;
    let mut collected_partial_entry = false;
    let mut retried_put = false;
    for _ in 0..16_384 {
        if !collected_entry
            && session
                .hybrid
                .current
                .as_ref()
                .and_then(|current| current.entry.as_ref())
                .is_some_and(|entry| entry.key.is_none() && entry.value.is_none())
        {
            let roots_without_entry = session.roots.len()
                + session.traversal.nodes.len()
                + session
                    .hybrid
                    .current
                    .as_ref()
                    .unwrap()
                    .semantic_roots
                    .len();
            assert_eq!(
                session.root_count(),
                roots_without_entry + 2,
                "the in-progress Hybrid key and value remain collection roots"
            );
            compact_fragment_detach_session_for_test(&mut owner, &domain.lease, &mut session);
            collected_entry = true;
            continue;
        }
        if !collected_partial_entry
            && session
                .hybrid
                .current
                .as_ref()
                .and_then(|current| current.entry.as_ref())
                .is_some_and(|entry| entry.key.is_some() && entry.value.is_none())
        {
            let roots_without_entry = session.roots.len()
                + session.traversal.nodes.len()
                + session
                    .hybrid
                    .current
                    .as_ref()
                    .unwrap()
                    .semantic_roots
                    .len();
            assert_eq!(
                session.root_count(),
                roots_without_entry + 1,
                "only the unresolved Hybrid value remains a collection root"
            );
            compact_fragment_detach_session_for_test(&mut owner, &domain.lease, &mut session);
            collected_partial_entry = true;
            continue;
        }
        if !retried_put
            && session.hybrid.current.as_ref().is_some_and(|current| {
                current
                    .entry
                    .as_ref()
                    .is_some_and(|entry| entry.key.is_some() && entry.value.is_some())
            })
        {
            let current = session.hybrid.current.as_ref().unwrap();
            let position = current.position;
            assert_eq!(current.store.len(), 1);
            assert_eq!(
                current
                    .entry
                    .as_ref()
                    .and_then(|entry| entry.value.as_ref())
                    .and_then(PersistentRoot::fragment_backing_strong_count),
                Some(1),
                "the compound overlay value owns one independently replaceable Fragment"
            );
            assert!(
                session.hybrid.detached_roots.is_empty(),
                "direct Fragment roots are not memoized across map entries"
            );
            arm_persistent_map_fault(PersistentMapFault::BeforeKernelMutation);
            assert!(matches!(
                owner
                    .advance_fragment_root_batch_detach(&domain.lease, &mut session)
                    .unwrap(),
                RegionSetFragmentDetachProgress::NeedEntryAllocation { work_charged: 0 }
            ));
            assert_eq!(
                session.hybrid.current.as_ref().unwrap().position,
                position,
                "allocation refusal retains the completed entry without replay"
            );
            let restored = session.hybrid.current.as_ref().unwrap();
            assert_eq!(restored.store.len(), 1);
            assert_eq!(
                restored
                    .entry
                    .as_ref()
                    .and_then(|entry| entry.value.as_ref())
                    .and_then(PersistentRoot::fragment_backing_strong_count),
                Some(1),
                "allocation refusal restores the exact exclusive Fragment owner"
            );
            retried_put = true;
            continue;
        }
        match owner
            .advance_fragment_root_batch_detach(&domain.lease, &mut session)
            .unwrap()
        {
            RegionSetFragmentDetachProgress::Pending { work_charged: 1 } => {}
            RegionSetFragmentDetachProgress::NeedCapacity {
                work_charged: 0,
                need,
            } => {
                if !refused_capacity {
                    let root_count = session.root_count();
                    assert!(matches!(
                        owner
                            .advance_fragment_root_batch_detach(&domain.lease, &mut session)
                            .unwrap(),
                        RegionSetFragmentDetachProgress::NeedCapacity {
                            work_charged: 0,
                            need: repeated,
                        } if repeated == need
                    ));
                    assert_eq!(session.root_count(), root_count);
                    refused_capacity = true;
                }
                owner
                    .try_reserve_fragment_root_batch_detach_capacity(&mut session, need)
                    .unwrap();
            }
            RegionSetFragmentDetachProgress::NeedResidentSemanticRoot {
                work_charged: 0,
                need,
                placeholder_prepared: false,
            } => {
                owner
                    .prepare_fragment_root_batch_detach_semantic_root(&mut session, &need)
                    .unwrap();
                if !collected_need {
                    compact_fragment_detach_session_for_test(
                        &mut owner,
                        &domain.lease,
                        &mut session,
                    );
                    collected_need = true;
                }
            }
            RegionSetFragmentDetachProgress::NeedResidentSemanticRoot {
                work_charged: 0,
                need,
                placeholder_prepared: true,
            } => owner
                .fulfill_fragment_root_batch_detach_semantic_root(
                    &domain.lease,
                    &mut session,
                    &need,
                )
                .unwrap(),
            RegionSetFragmentDetachProgress::Ready { work_charged: 0 } => break,
            _ => panic!("detach session returned an unexpected progress shape"),
        }
    }
    assert!(refused_capacity);
    assert!(collected_need);
    assert!(collected_entry);
    assert!(collected_partial_entry);
    assert!(retried_put);
    let detached = owner
        .finish_fragment_root_batch_detach(&domain.lease, session)
        .unwrap();
    drop(detached.fragment);
    owner.close();
}

#[test]
fn partial_hybrid_detach_cancellation_retains_resource_until_retirement() {
    let domain = Domain::new();
    let (resource_ref, _close_calls, drops) = resource_fixture(None);
    let base = Arc::new(PersistentMapStore::new_hamt_dynamic(domain.vm.clone()));
    let overlay_hash = base.map_update_hash_for_test(&persistent_small(1)).unwrap();
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(resource(resource_ref)),
                Some(ResidentDescriptorInput::MapOrigin(
                    ResidentMapOriginDescriptor::new([
                        ExecutionWord::small(1).unwrap(),
                        external_word(1),
                    ]),
                )),
            ]
            .into_boxed_slice(),
            hamt_descriptors: vec![hybrid_hamt_descriptor_for_store_origin_hash(
                base,
                2,
                2,
                overlay_hash,
            )]
            .into_boxed_slice(),
            descriptor_capacity: 3,
        },
    )
    .unwrap();
    let mut session = owner
        .start_fragment_root_batch_detach(&domain.lease, vec![external_word(3)])
        .unwrap();
    let mut partial_value = false;
    for _ in 0..16_384 {
        if session
            .hybrid
            .current
            .as_ref()
            .and_then(|current| current.entry.as_ref())
            .is_some_and(|entry| entry.value.is_some())
        {
            partial_value = true;
            break;
        }
        match owner
            .advance_fragment_root_batch_detach(&domain.lease, &mut session)
            .unwrap()
        {
            RegionSetFragmentDetachProgress::Pending {
                work_charged: 0 | 1,
            } => {}
            RegionSetFragmentDetachProgress::NeedCapacity {
                work_charged: 0,
                need,
            } => owner
                .try_reserve_fragment_root_batch_detach_capacity(&mut session, need)
                .unwrap(),
            RegionSetFragmentDetachProgress::NeedResidentSemanticRoot {
                work_charged: 0,
                need,
                placeholder_prepared: false,
            } => owner
                .prepare_fragment_root_batch_detach_semantic_root(&mut session, &need)
                .unwrap(),
            RegionSetFragmentDetachProgress::NeedResidentSemanticRoot {
                work_charged: 0,
                need,
                placeholder_prepared: true,
            } => owner
                .fulfill_fragment_root_batch_detach_semantic_root(
                    &domain.lease,
                    &mut session,
                    &need,
                )
                .unwrap(),
            _ => panic!("partial resource detach returned unexpected progress"),
        }
    }
    assert!(
        partial_value,
        "the bounded detach reaches an owned value before map publication"
    );
    assert_eq!(session.hybrid.current.as_ref().unwrap().position, 0);
    let cancellation = session.into_cancellation();
    owner.close();
    assert_eq!(
        drops.load(Ordering::SeqCst),
        0,
        "only immutable cancellation sources retain the resource after owner close"
    );
    cancellation.retire().unwrap();
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

#[test]
fn bounded_fragment_detach_rejects_an_active_hybrid_cycle_without_mutation() {
    let domain = Domain::new();
    let base = Arc::new(PersistentMapStore::new_hamt_dynamic(domain.vm.clone()));
    let overlay_hash = base.map_update_hash_for_test(&persistent_small(1)).unwrap();
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![Some(ResidentDescriptorInput::MapOrigin(
                ResidentMapOriginDescriptor::new([
                    ExecutionWord::small(1).unwrap(),
                    ExecutionWord::nil(),
                ]),
            ))]
            .into_boxed_slice(),
            hamt_descriptors: vec![hybrid_hamt_descriptor_for_store_origin_hash(
                base,
                1,
                1,
                overlay_hash,
            )]
            .into_boxed_slice(),
            descriptor_capacity: 2,
        },
    )
    .unwrap();
    let root = external_word(2);
    owner
        .overwrite_descriptor_child_for_test(NonZeroU32::new(1).unwrap(), 1, root)
        .unwrap();
    let before = owner_projection_state(&owner);
    assert!(matches!(
        owner.start_fragment_root_batch_detach(&domain.lease, vec![root]),
        Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant)
    ));
    assert_eq!(owner_projection_state(&owner), before);
    owner.close();
}

#[test]
fn bounded_fragment_detach_materializes_nested_shared_hybrid_dag_once() {
    for child_first in [false, true] {
        for collect in [false, true] {
            check_nested_shared_hybrid_detach(child_first, collect);
        }
    }
}

fn check_nested_shared_hybrid_detach(child_first: bool, collect: bool) {
    let domain = Domain::new();
    let child_base = Arc::new(PersistentMapStore::new_hamt_dynamic(domain.vm.clone()));
    let child_hash = child_base
        .map_update_hash_for_test(&persistent_small(3))
        .unwrap();
    let parent_base = Arc::new(PersistentMapStore::new_hamt_dynamic(domain.vm.clone()));
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(ResidentDescriptorInput::MapOrigin(
                    ResidentMapOriginDescriptor::new([
                        ExecutionWord::small(3).unwrap(),
                        ExecutionWord::small(30).unwrap(),
                    ]),
                )),
                Some(ResidentDescriptorInput::MapOrigin(
                    ResidentMapOriginDescriptor::new([external_word(3), external_word(3)]),
                )),
            ]
            .into_boxed_slice(),
            hamt_descriptors: vec![
                hybrid_hamt_descriptor_for_store_origin_hash(child_base, 2, 1, child_hash),
                hybrid_hamt_descriptor_for_store_origin_hash(parent_base, 3, 2, 17),
            ]
            .into_boxed_slice(),
            descriptor_capacity: 4,
        },
    )
    .unwrap();
    let (roots, parent_index, child_index) = if child_first {
        (vec![external_word(3), external_word(4)], 1, 0)
    } else {
        (vec![external_word(4), external_word(3)], 0, 1)
    };
    let root_count = roots.len();
    let mut session = owner
        .start_fragment_root_batch_detach(&domain.lease, roots)
        .unwrap();
    assert_eq!(session.traversal.hybrid_nodes.len(), 2);
    assert_eq!(session.hybrid.order.len(), 2);
    if collect {
        compact_fragment_detach_session_for_test(&mut owner, &domain.lease, &mut session);
    }
    finish_fragment_detach_session_for_test(&mut owner, &domain.lease, &mut session);
    assert_eq!(session.hybrid.replacements.len(), 2);
    assert_eq!(
        session.hybrid.detached_roots.len(),
        1,
        "the repeated nested Hybrid key/value is detached once and cloned by owner"
    );
    // The detached parent owns one actual child Store for both roles before
    // receiver copying selects canonical resident small-map representations.
    {
        let child = &session.hybrid.replacements[0].store;
        assert_eq!(detached_store_small_pairs(child), vec![(3, 30)]);
        let pairs = session.hybrid.replacements[1]
            .store
            .persistent_term_snapshot()
            .unwrap();
        let [(PersistentMapPairRoot::NestedMap(key), PersistentMapPairRoot::NestedMap(value))] =
            pairs.as_slice()
        else {
            panic!("the materialized parent retains its nested map in both roles");
        };
        assert!(std::ptr::eq(key.store(), child.as_ref()));
        assert!(std::ptr::eq(value.store(), child.as_ref()));
    }
    let detached = owner
        .finish_fragment_root_batch_detach(&domain.lease, session)
        .unwrap();
    let mut receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let installed = receiver
        .install_fragment_root_batch(
            &domain.lease,
            Box::new([]),
            detached.fragment,
            root_count,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    assert_eq!(
        resident_map_pairs(&receiver, installed.exported_roots[parent_index]),
        vec![(
            installed.exported_roots[child_index],
            installed.exported_roots[child_index],
        )],
        "both roles and the explicit child export share the same resident word"
    );
    assert_eq!(
        resident_map_pairs(&receiver, installed.exported_roots[child_index]),
        vec![(
            ExecutionWord::small(3).unwrap(),
            ExecutionWord::small(30).unwrap(),
        )]
    );
    receiver.close();
    owner.close();
}

fn rooted_hash_for_detach_test(
    owner: &RegionSetOwner,
    domain: &Domain,
    root: ExecutionWord,
) -> u64 {
    let qualification = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&EtfTerm::Nil)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let capability = qualification.lexical_semantic_capability();
    let mut roots = vec![root];
    let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
    loop {
        match owner
            .start_or_resume_map_update_rooted_hash(
                &domain.lease,
                83,
                0,
                PreparedMapUpdateResidentRootSet::new(&roots, &[]),
                &mut workspace,
                &capability,
                64,
            )
            .unwrap()
        {
            PreparedMapUpdateCandidateSemanticProgress::Pending { .. } => {}
            PreparedMapUpdateCandidateSemanticProgress::NeedHashCapacity { .. } => {
                workspace.try_reserve_pending_hash_capacity().unwrap();
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedBindingCapacity { .. } => {
                workspace.try_reserve_pending_binding_capacity().unwrap();
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedResidentIdentityCapacity { .. } => {
                workspace
                    .try_reserve_pending_resident_identity_capacity()
                    .unwrap();
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedHybridScheduleCapacity { .. } => {
                workspace
                    .try_reserve_pending_hybrid_schedule_capacity()
                    .unwrap();
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRoot {
                need, ..
            } => {
                let mut child = ExecutionWord::nil();
                owner
                    .fulfill_map_update_resident_semantic_root(
                        &domain.lease,
                        roots[need.source_role()],
                        83,
                        need.source_role(),
                        &need,
                        &mut child,
                    )
                    .unwrap();
                let role = roots.len();
                roots.push(child);
                workspace.bind_resident_semantic_root(&need, role).unwrap();
            }
            PreparedMapUpdateCandidateSemanticProgress::RetireDuplicateResidentRoot {
                duplicate_role,
                ..
            } => {
                assert_eq!(duplicate_role + 1, roots.len());
                roots.pop();
            }
            PreparedMapUpdateCandidateSemanticProgress::ReadyHash { hash, .. } => return hash,
            other => panic!("rooted detach fixture hash returned {other:?}"),
        }
    }
}

#[test]
fn detached_head_reuses_resident_literal_after_graft_discovery() {
    for child_first in [false, true] {
        let domain = Domain::new();
        let literal = EtfTerm::Map(
            (0..33)
                .map(|key| {
                    (
                        EtfTerm::SmallInteger(key),
                        EtfTerm::Tuple(vec![EtfTerm::Binary(vec![key; 128])]),
                    )
                })
                .collect(),
        );
        let cohort = domain
            .lease
            .activate_module_literal_image(
                &[ModuleLiteralInput::etf(&literal)],
                module_literal_activation_identity(),
                |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
            )
            .unwrap();
        let literal_area = cohort
            .resident_literal_area()
            .expect("the activated module owns one immutable literal area")
            .clone();
        // This fixture models a runtime-published module. A prepared standalone
        // image remains copy-only until its publisher enables area admission.
        literal_area.enable_admission().unwrap();
        let mut sender = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let mut sender_roots = Vec::new();
        let parent_index =
            append_canonical_direct_map(&mut sender, &domain, &mut sender_roots, &[]);
        let imported = sender
            .install_prepared_same_vm_module_literal_batch(
                &domain.lease,
                sender_roots.clone().into_boxed_slice(),
                prepare_module_literal_batch(&cohort, &[0], &domain.lease),
                RegionSetFragmentInstallVHeapBase::default(),
            )
            .unwrap();
        if let Some(rewritten) = imported.rewritten_existing_roots {
            sender_roots = rewritten.into_vec();
        }
        let child = imported.exported_roots[0];
        sender_roots.push(child);
        let parent = sender_roots[parent_index];
        let hash = rooted_hash_for_detach_test(&sender, &domain, child);
        let receipt = sender
            .prepare_map_update_point_receipt(
                &domain.lease,
                81,
                parent_index,
                parent,
                sender_roots.len() - 1,
                child,
                sender_roots.len() - 1,
                child,
                hash,
                PreparedMapUpdatePointRoute::FlatInsert {
                    insertion: 0,
                    pair_count: 0,
                },
            )
            .unwrap();
        let RegionSetMapUpdatePointCommit::Changed {
            rewritten_existing_roots: roots,
            result_root_ordinal,
            ..
        } = sender
            .install_prepared_map_update_point(
                &domain.lease,
                81,
                sender_roots.clone().into_boxed_slice(),
                receipt,
            )
            .unwrap()
        else {
            panic!("the absent compound key updates the direct parent map");
        };
        sender_roots = roots.into_vec();
        let parent = sender_roots[result_root_ordinal];
        // Hide the certified child below a declared tuple export. Root-only
        // pre-seeding cannot discover it before the parent's nested graft.
        let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
            let child = builder.existing(roots.get(0).unwrap())?;
            let shell = builder.tuple(&[child])?;
            builder.select_result(shell)
        })
        .unwrap()
        .prepare_same_vm_process_term_build(
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            TermBuildRootMap::from_complete_inventory_ordinals(2, Box::new([1])).unwrap(),
        )
        .unwrap();
        let shell = sender
            .install_prepared_term_build(
                &domain.lease,
                sender_roots.clone().into_boxed_slice(),
                RegionSetFragmentInstallVHeapBase::default(),
                plan,
            )
            .unwrap();
        let parent = shell
            .rewritten_existing_roots
            .as_ref()
            .map_or(parent, |roots| roots[0]);
        let (roots, parent_index, shell_index) = if child_first {
            (vec![shell.exported_root, parent], 1, 0)
        } else {
            (vec![parent, shell.exported_root], 0, 1)
        };
        let mut session = sender
            .start_fragment_root_batch_detach(&domain.lease, roots)
            .unwrap();
        finish_fragment_detach_session_for_test(&mut sender, &domain.lease, &mut session);
        let detached = sender
            .finish_fragment_root_batch_detach(&domain.lease, session)
            .unwrap();
        let mut receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let resident = receiver
            .install_prepared_same_vm_module_literal_batch(
                &domain.lease,
                Box::new([]),
                prepare_module_literal_batch(&cohort, &[0], &domain.lease),
                RegionSetFragmentInstallVHeapBase::default(),
            )
            .unwrap()
            .exported_roots[0];
        let resident_area_slot = {
            let source = LiveB5Source::open_region_set_detach(&receiver).unwrap();
            let DecodedExecutionWord::External(reference) = resident.decode().unwrap() else {
                panic!("the published literal root uses its area binding");
            };
            let (_, bound_area) = source
                .literal_area_binding(reference, RelocationWordLocation::Root(0))
                .unwrap();
            assert!(bound_area.same_source(&literal_area));
            reference.owner_slot()
        };
        let before = owner_projection_state(&receiver);
        let installed = receiver
            .install_fragment_root_batch(
                &domain.lease,
                Box::new([resident]),
                detached.fragment,
                2,
                RegionSetFragmentInstallVHeapBase::default(),
            )
            .unwrap();
        let resident = installed.rewritten_existing_roots[0];
        assert_eq!(
            resident_map_pairs(&receiver, installed.exported_roots[parent_index]),
            vec![(resident, resident)]
        );
        let shell_child = receiver
            .with_term_ref(
                &domain.lease,
                installed.exported_roots[shell_index],
                |term| term.tuple_element_word(0).unwrap().unwrap(),
            )
            .unwrap();
        assert_eq!(
            shell_child, resident,
            "literal reuse wins in both discovery orders"
        );
        let after = owner_projection_state(&receiver);
        assert_eq!(
            after.descriptor.cold_len, before.descriptor.cold_len,
            "direct map grafts add no cold proxy or duplicate area binding"
        );
        let source = LiveB5Source::open_region_set_detach(&receiver).unwrap();
        let DecodedExecutionWord::External(reference) = resident.decode().unwrap() else {
            panic!("the retained literal root still uses its area binding");
        };
        let (_, bound_area) = source
            .literal_area_binding(reference, RelocationWordLocation::Root(0))
            .unwrap();
        assert!(bound_area.same_source(&literal_area));
        assert_eq!(reference.owner_slot(), resident_area_slot);
        receiver.close();
        sender.close();
    }
}

#[test]
fn detached_distinct_heads_sharing_store_keep_exact_identity() {
    let domain = Domain::new();
    let store = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domain.vm.clone(),
            vec![(persistent_small(7), persistent_small(70))],
        )
        .unwrap(),
    );
    let mut sender = RegionSetOwner::build(&domain.lease, hamt_only_input(&store, 2, 2)).unwrap();
    let mut session = sender
        .start_fragment_root_batch_detach(
            &domain.lease,
            vec![external_word(1), external_word(2), external_word(1)],
        )
        .unwrap();
    compact_fragment_detach_session_for_test(&mut sender, &domain.lease, &mut session);
    finish_fragment_detach_session_for_test(&mut sender, &domain.lease, &mut session);
    let refreshed_roots = session.roots.to_vec();
    let detached = sender
        .finish_fragment_root_batch_detach(&domain.lease, session)
        .unwrap();
    let mut receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let before = owner_projection_state(&receiver);
    assert!(
        receiver
            .install_fragment_root_batch_with_fault(
                &domain.lease,
                Box::new([]),
                detached.fragment,
                3,
                RegionSetFragmentInstallVHeapBase::default(),
                FragmentHeapCopyFaultPoint::AfterPlanning,
            )
            .is_err()
    );
    assert_eq!(
        owner_projection_state(&receiver),
        before,
        "refused qualified-head preparation leaves the published receiver unchanged"
    );
    let mut session = sender
        .start_fragment_root_batch_detach(&domain.lease, refreshed_roots)
        .unwrap();
    finish_fragment_detach_session_for_test(&mut sender, &domain.lease, &mut session);
    let detached = sender
        .finish_fragment_root_batch_detach(&domain.lease, session)
        .unwrap();
    let installed = receiver
        .install_fragment_root_batch(
            &domain.lease,
            Box::new([]),
            detached.fragment,
            3,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    assert_ne!(
        installed.exported_roots[0], installed.exported_roots[1],
        "distinct inventoried heads remain distinct even when their backing Store is shared"
    );
    assert_eq!(
        installed.exported_roots[0], installed.exported_roots[2],
        "a repeated original head retains its boxed identity"
    );
    for word in installed.exported_roots.iter().copied() {
        assert_eq!(
            resident_map_pairs(&receiver, word),
            vec![(
                ExecutionWord::small(7).unwrap(),
                ExecutionWord::small(70).unwrap(),
            )]
        );
    }
    receiver.close();
    sender.close();
}

#[test]
fn yielding_semantic_pair_rebinds_distinct_children_after_collection() {
    run_yielding_semantic_pair_rebinds_distinct_children_after_collection(false);
}

#[test]
fn map_update_semantic_pair_orders_hybrid_entries_before_comparison() {
    const PRODUCTION_SEMANTIC_WORK_BUDGET: usize = 64;
    let domain = Domain::new();
    let qualification = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&EtfTerm::Nil)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let capability = qualification.lexical_semantic_capability();
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(ResidentDescriptorInput::MapOrigin(
                    ResidentMapOriginDescriptor::new([
                        ExecutionWord::small(0).unwrap(),
                        ExecutionWord::small(0).unwrap(),
                    ]),
                )),
                Some(ResidentDescriptorInput::FlatMap(
                    ResidentFlatMapDescriptor::new(
                        2,
                        FlatMapPhysicalOrder::CanonicalAtBuild,
                        vec![
                            ExecutionWord::small(0).unwrap(),
                            ExecutionWord::small(0).unwrap(),
                            ExecutionWord::small(1).unwrap(),
                            ExecutionWord::small(10).unwrap(),
                        ]
                        .into_boxed_slice(),
                    )
                    .unwrap(),
                )),
            ]
            .into_boxed_slice(),
            hamt_descriptors: vec![hybrid_hamt_descriptor_for_origin_pair(&domain, 2, 1, 0)]
                .into_boxed_slice(),
            descriptor_capacity: 3,
        },
    )
    .unwrap();
    let mut roots = vec![external_word(3), external_word(2)];
    let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
    let mut calls = 0_usize;
    let mut collected_during_order = false;
    let mut expect_fresh_projection = false;
    let mut observed_parent_projection_hit = false;
    let equal = loop {
        calls += 1;
        let work_budget = if expect_fresh_projection || observed_parent_projection_hit {
            1
        } else {
            PRODUCTION_SEMANTIC_WORK_BUDGET
        };
        ROOTED_SEMANTIC_PARENT_PROJECTION_HITS.with(|hits| hits.set(0));
        ROOTED_SEMANTIC_PARENT_PROJECTION_MISSES.with(|misses| misses.set(0));
        let progress = owner.start_or_resume_map_update_semantic_pair(
            &domain.lease,
            57,
            &mut workspace,
            PreparedMapUpdateResidentRootSet::new(&roots, &[]),
            &capability,
            PreparedLexicalSemanticPurpose::ExactEquality,
            PreparedLexicalSemanticOperandRef::Resident(roots[0]),
            Some(0),
            None,
            PreparedLexicalSemanticOperandRef::Resident(roots[1]),
            Some(1),
            None,
            work_budget,
        );
        let invocation_hits = ROOTED_SEMANTIC_PARENT_PROJECTION_HITS.with(|hits| hits.get());
        let invocation_misses =
            ROOTED_SEMANTIC_PARENT_PROJECTION_MISSES.with(|misses| misses.get());
        if invocation_hits > 0 {
            assert_eq!(
                work_budget, PRODUCTION_SEMANTIC_WORK_BUDGET,
                "a parent projection hit must occur inside one budget-64 invocation"
            );
            observed_parent_projection_hit = true;
        }
        if expect_fresh_projection {
            assert!(
                invocation_misses > 0,
                "collection must force parent requalification on the resumed call"
            );
            expect_fresh_projection = false;
        }
        let progress = progress.unwrap_or_else(|failure| {
                panic!(
                    "ordered Hybrid equality failed after {calls} calls, main capacity {}, main active {}, schedules {}: {failure:?}",
                    workspace.semantic.pair_tasks.capacity(),
                    workspace.semantic.is_active(),
                    workspace.map_schedules.iter().filter_map(PreparedMapUpdateResidentMapScheduleIn::hybrid).count(),
                )
            });
        let check_work_charged = |work_charged: usize, budget_one_charge: usize| {
            assert!(work_charged <= work_budget);
            if work_budget == 1 {
                assert_eq!(work_charged, budget_one_charge);
            }
        };
        match progress {
            PreparedMapUpdateCandidateSemanticProgress::Pending { work_charged } => {
                assert!(work_charged > 0);
                check_work_charged(work_charged, 1);
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedPairCapacity {
                work_charged, ..
            } => {
                check_work_charged(work_charged, 0);
                workspace.try_reserve_pending_pair_capacity().unwrap()
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedBindingCapacity {
                work_charged,
                ..
            } => {
                check_work_charged(work_charged, 0);
                workspace.try_reserve_pending_binding_capacity().unwrap()
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedResidentIdentityCapacity {
                work_charged,
            } => {
                check_work_charged(work_charged, 0);
                workspace
                    .try_reserve_pending_resident_identity_capacity()
                    .unwrap()
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedHybridScheduleCapacity {
                work_charged,
            } => {
                check_work_charged(work_charged, 0);
                workspace
                    .try_reserve_pending_hybrid_schedule_capacity()
                    .unwrap()
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRoot {
                work_charged,
                need,
            } => {
                check_work_charged(work_charged, 0);
                if !collected_during_order {
                    let state = workspace.map_schedules[0].hybrid().unwrap().state;
                    let tasks = workspace.map_schedules[0]
                        .hybrid()
                        .unwrap()
                        .order_semantic
                        .pair_tasks
                        .clone();
                    let scalar = workspace.map_schedules[0]
                        .hybrid()
                        .unwrap()
                        .order_semantic
                        .scalar_cursor;
                    assert!(matches!(state, PreparedMapUpdateHybridScheduleState::Order));
                    owner
                        .compact_stopped_roots(
                            &domain.lease,
                            RegionSetCollectionKind::Full,
                            &mut roots,
                        )
                        .unwrap();
                    owner
                        .refresh_map_update_candidate_semantics_after_collection(
                            &domain.lease,
                            57,
                            &mut workspace,
                            &roots,
                            &[],
                        )
                        .unwrap();
                    expect_fresh_projection = true;
                    assert_eq!(workspace.map_schedules[0].hybrid().unwrap().state, state);
                    assert_eq!(
                        workspace.map_schedules[0]
                            .hybrid()
                            .unwrap()
                            .order_semantic
                            .pair_tasks,
                        tasks
                    );
                    assert_eq!(
                        workspace.map_schedules[0]
                            .hybrid()
                            .unwrap()
                            .order_semantic
                            .scalar_cursor,
                        scalar
                    );
                    assert!(workspace.expects_resident_semantic_root(&need));
                    collected_during_order = true;
                }
                let mut child = ExecutionWord::nil();
                owner
                    .fulfill_map_update_resident_semantic_root(
                        &domain.lease,
                        roots[need.source_role()],
                        57,
                        need.source_role(),
                        &need,
                        &mut child,
                    )
                    .unwrap();
                let role = roots.len();
                roots.push(child);
                workspace.bind_resident_semantic_root(&need, role).unwrap();
            }
            PreparedMapUpdateCandidateSemanticProgress::Ready {
                work_charged,
                equal,
            } => {
                check_work_charged(work_charged, 1);
                break equal;
            }
            other => panic!("ordered Hybrid equality returned {other:?}"),
        }
    };
    let schedule = &workspace.map_schedules[0].hybrid().unwrap();
    assert!(collected_during_order);
    assert!(
        equal,
        "ordered state {:?}, entries {:?}, roots {:?}",
        schedule.state,
        schedule.entries,
        roots.iter().map(|word| word.raw()).collect::<Vec<_>>()
    );
    assert_eq!(
        schedule.state,
        PreparedMapUpdateHybridScheduleState::ReadyOrdered
    );
    assert!(matches!(
        schedule.entries[0].checkpoint,
        PreparedMapUpdateHybridEntryCheckpoint::Base(_)
    ));
    assert!(matches!(
        schedule.entries[1].checkpoint,
        PreparedMapUpdateHybridEntryCheckpoint::Overlay(_)
    ));
    assert!(matches!(
        schedule.entries[schedule.permutation[0]].checkpoint,
        PreparedMapUpdateHybridEntryCheckpoint::Overlay(_)
    ));
    assert!(matches!(
        schedule.entries[schedule.permutation[1]].checkpoint,
        PreparedMapUpdateHybridEntryCheckpoint::Base(_)
    ));
    assert!(
        observed_parent_projection_hit,
        "one production-budget call should reuse its parent projection"
    );
    assert!(!expect_fresh_projection);

    workspace.clear();
    roots.truncate(2);
    assert_eq!(
        try_finish_map_update_semantic_pair_for_test(
            &owner,
            &domain.lease,
            &capability,
            57,
            &mut workspace,
            &mut roots,
            PreparedLexicalSemanticPurpose::ExactEquality,
            1,
            0,
            None,
            8,
        )
        .unwrap(),
        PreparedLexicalSemanticResult::Equality(true),
        "resident Hybrid equality is symmetric"
    );

    workspace.clear();
    roots.truncate(2);
    assert_eq!(
        try_finish_map_update_semantic_pair_for_test(
            &owner,
            &domain.lease,
            &capability,
            57,
            &mut workspace,
            &mut roots,
            PreparedLexicalSemanticPurpose::EquivalentEquality,
            0,
            1,
            None,
            1,
        )
        .unwrap(),
        PreparedLexicalSemanticResult::Equality(true)
    );

    workspace.clear();
    roots.truncate(2);
    assert_eq!(
        try_finish_map_update_semantic_pair_for_test(
            &owner,
            &domain.lease,
            &capability,
            57,
            &mut workspace,
            &mut roots,
            PreparedLexicalSemanticPurpose::ArithmeticOrder,
            0,
            1,
            None,
            1,
        )
        .unwrap(),
        PreparedLexicalSemanticResult::Ordering(core::cmp::Ordering::Equal)
    );

    workspace.clear();
    roots.truncate(2);
    assert_eq!(
        try_finish_map_update_semantic_pair_for_test(
            &owner,
            &domain.lease,
            &capability,
            57,
            &mut workspace,
            &mut roots,
            PreparedLexicalSemanticPurpose::TotalOrder,
            0,
            1,
            None,
            1,
        )
        .unwrap(),
        PreparedLexicalSemanticResult::Ordering(core::cmp::Ordering::Equal)
    );

    workspace.clear();
    roots.truncate(2);
    assert_eq!(
        try_finish_map_update_semantic_pair_for_test(
            &owner,
            &domain.lease,
            &capability,
            57,
            &mut workspace,
            &mut roots,
            PreparedLexicalSemanticPurpose::FlatMapKeyOrder,
            0,
            1,
            None,
            1,
        )
        .unwrap(),
        PreparedLexicalSemanticResult::Ordering(core::cmp::Ordering::Equal)
    );

    owner.close();
}

#[test]
fn map_update_ordered_hybrid_rejects_a_cross_side_duplicate_key() {
    let domain = Domain::new();
    let qualification = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&EtfTerm::Nil)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let capability = qualification.lexical_semantic_capability();
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(ResidentDescriptorInput::MapOrigin(
                    ResidentMapOriginDescriptor::new([
                        ExecutionWord::small(1).unwrap(),
                        ExecutionWord::small(99).unwrap(),
                    ]),
                )),
                Some(ResidentDescriptorInput::FlatMap(
                    ResidentFlatMapDescriptor::new(
                        2,
                        FlatMapPhysicalOrder::CanonicalAtBuild,
                        vec![
                            ExecutionWord::small(0).unwrap(),
                            ExecutionWord::small(0).unwrap(),
                            ExecutionWord::small(1).unwrap(),
                            ExecutionWord::small(10).unwrap(),
                        ]
                        .into_boxed_slice(),
                    )
                    .unwrap(),
                )),
            ]
            .into_boxed_slice(),
            hamt_descriptors: vec![hybrid_hamt_descriptor_for_origin_pair(&domain, 2, 1, 1)]
                .into_boxed_slice(),
            descriptor_capacity: 3,
        },
    )
    .unwrap();
    let mut roots = vec![external_word(3), external_word(2)];
    let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
    let result = try_finish_map_update_semantic_pair_for_test(
        &owner,
        &domain.lease,
        &capability,
        58,
        &mut workspace,
        &mut roots,
        PreparedLexicalSemanticPurpose::TotalOrder,
        0,
        1,
        None,
        1,
    );
    assert!(
        result.is_err(),
        "duplicate result {result:?}, schedule {:?}",
        workspace
            .map_schedules
            .first()
            .and_then(PreparedMapUpdateResidentMapScheduleIn::hybrid)
            .map(|schedule| (schedule.state, schedule.entries.clone()))
    );
    let failure = result.unwrap_err();
    assert_eq!(
        failure.rejection,
        PreparedMapUpdateCandidateSemanticRejection::Plan(
            PreparedMapUpdateSemanticPlanRejection::SourceChanged,
        )
    );
    assert!(workspace.is_clear());
    owner.close();
}

#[test]
fn map_update_ordered_hybrid_schedules_terminate_a_mutual_cycle() {
    let domain = Domain::new();
    let qualification = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&EtfTerm::Nil)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let capability = qualification.lexical_semantic_capability();
    let finite_key_store = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domain.vm.clone(),
            vec![
                (persistent_small(0), persistent_small(0)),
                (persistent_small(1), persistent_small(1)),
            ],
        )
        .unwrap(),
    );
    let finite_key = PersistentRoot::from_nested_store_edge(
        PersistentNestedStoreEdge::from_shared(finite_key_store),
    );
    let store = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domain.vm.clone(),
            vec![(finite_key, persistent_small(10))],
        )
        .unwrap(),
    );
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(ResidentDescriptorInput::MapOrigin(
                    ResidentMapOriginDescriptor::new([
                        external_word(4),
                        ExecutionWord::small(99).unwrap(),
                    ]),
                )),
                Some(ResidentDescriptorInput::MapOrigin(
                    ResidentMapOriginDescriptor::new([
                        external_word(3),
                        ExecutionWord::small(99).unwrap(),
                    ]),
                )),
            ]
            .into_boxed_slice(),
            hamt_descriptors: vec![
                hybrid_hamt_descriptor_for_store_origin_hash(Arc::clone(&store), 2, 1, 17),
                hybrid_hamt_descriptor_for_store_origin_hash(store, 3, 2, 19),
            ]
            .into_boxed_slice(),
            descriptor_capacity: 4,
        },
    )
    .unwrap();
    let mut roots = vec![external_word(3), external_word(4)];
    let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
    let mut saw_nested_requester = false;
    let failure = try_finish_map_update_semantic_pair_for_test(
        &owner,
        &domain.lease,
        &capability,
        59,
        &mut workspace,
        &mut roots,
        PreparedLexicalSemanticPurpose::ExactEquality,
        0,
        1,
        Some(&mut saw_nested_requester),
        1,
    )
    .unwrap_err();
    assert_eq!(
        failure.rejection,
        PreparedMapUpdateCandidateSemanticRejection::Semantic(
            PreparedLexicalSemanticWorkspaceRejection::CyclicSemanticSource,
        )
    );
    assert!(saw_nested_requester);
    assert!(workspace.is_clear());
    owner.close();
}

#[test]
fn map_update_ordered_hybrid_schedules_share_one_dag_child() {
    let domain = Domain::new();
    let qualification = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&EtfTerm::Nil)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let capability = qualification.lexical_semantic_capability();
    let finite_key_store = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domain.vm.clone(),
            vec![
                (persistent_small(2), persistent_small(2)),
                (persistent_small(3), persistent_small(3)),
            ],
        )
        .unwrap(),
    );
    let finite_key = PersistentRoot::from_nested_store_edge(
        PersistentNestedStoreEdge::from_shared(finite_key_store),
    );
    let parent_store = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domain.vm.clone(),
            vec![(finite_key, persistent_small(10))],
        )
        .unwrap(),
    );
    let child_store = persistent_store(&domain);
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(ResidentDescriptorInput::MapOrigin(
                    ResidentMapOriginDescriptor::new([
                        ExecutionWord::small(0).unwrap(),
                        ExecutionWord::small(0).unwrap(),
                    ]),
                )),
                Some(ResidentDescriptorInput::MapOrigin(
                    ResidentMapOriginDescriptor::new([
                        external_word(4),
                        ExecutionWord::small(99).unwrap(),
                    ]),
                )),
                Some(ResidentDescriptorInput::MapOrigin(
                    ResidentMapOriginDescriptor::new([
                        external_word(4),
                        ExecutionWord::small(99).unwrap(),
                    ]),
                )),
            ]
            .into_boxed_slice(),
            hamt_descriptors: vec![
                hybrid_hamt_descriptor_for_store_origin_hash(child_store, 3, 1, 17),
                hybrid_hamt_descriptor_for_store_origin_hash(Arc::clone(&parent_store), 4, 2, 19),
                hybrid_hamt_descriptor_for_store_origin_hash(parent_store, 5, 3, 23),
            ]
            .into_boxed_slice(),
            descriptor_capacity: 6,
        },
    )
    .unwrap();
    let mut roots = vec![external_word(5), external_word(6), external_word(4)];
    let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
    let mut saw_nested_requester = false;
    assert_eq!(
        try_finish_map_update_semantic_pair_for_test(
            &owner,
            &domain.lease,
            &capability,
            60,
            &mut workspace,
            &mut roots,
            PreparedLexicalSemanticPurpose::ExactEquality,
            0,
            1,
            Some(&mut saw_nested_requester),
            1,
        )
        .unwrap(),
        PreparedLexicalSemanticResult::Equality(true)
    );
    assert!(saw_nested_requester);
    assert_eq!(
        workspace
            .map_schedules
            .iter()
            .filter_map(PreparedMapUpdateResidentMapScheduleIn::hybrid)
            .count(),
        3,
        "DAG schedules {:?}",
        workspace
            .map_schedules
            .iter()
            .filter_map(PreparedMapUpdateResidentMapScheduleIn::hybrid)
            .map(|schedule| (schedule.parent_role, schedule.requester))
            .collect::<Vec<_>>()
    );
    assert!(
        workspace
            .map_schedules
            .iter()
            .filter_map(PreparedMapUpdateResidentMapScheduleIn::hybrid)
            .all(|schedule| {
                schedule.state == PreparedMapUpdateHybridScheduleState::ReadyOrdered
            })
    );
    owner.close();
}

#[test]
fn map_update_activated_hash_survives_gc_without_a_resident_role() {
    let domain = Domain::new();
    let literal = EtfTerm::Tuple(vec![
        EtfTerm::BigInt(erly_etf::BigInt {
            sign: erly_etf::Sign::Positive,
            digits: (0_u8..=96).collect(),
        }),
        EtfTerm::List {
            elements: (0..32).map(EtfTerm::SmallInteger).collect(),
            tail: Box::new(EtfTerm::Nil),
        },
    ]);
    let qualification = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&literal)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let capability = qualification.lexical_semantic_capability();
    let selected = qualification
        .select_role(&qualification.roles()[0])
        .unwrap();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
    let resume = |owner: &RegionSetOwner,
                  workspace: &mut PreparedMapUpdateCandidateSemanticWorkspace| {
        selected
            .with_term_ref(|operand| {
                owner.start_or_resume_map_update_activated_hash(
                    &domain.lease,
                    44,
                    9_999,
                    workspace,
                    &capability,
                    &operand,
                    1,
                )
            })
            .unwrap()
    };
    assert!(matches!(
        resume(&owner, &mut workspace).unwrap(),
        PreparedMapUpdateCandidateSemanticProgress::NeedHashCapacity {
            work_charged: 0,
            ..
        }
    ));
    workspace.try_reserve_pending_hash_capacity().unwrap();
    loop {
        match resume(&owner, &mut workspace).unwrap() {
            PreparedMapUpdateCandidateSemanticProgress::Pending { work_charged: 1 } => break,
            PreparedMapUpdateCandidateSemanticProgress::NeedHashCapacity {
                work_charged: 0,
                ..
            } => workspace.try_reserve_pending_hash_capacity().unwrap(),
            other => panic!("activated hash setup returned {other:?}"),
        }
    }
    let tasks = workspace.semantic.hash_tasks.clone();
    let seen = workspace.semantic.hash_seen.clone();
    let scalar = workspace.semantic.scalar_cursor;
    let mut roots = Vec::new();
    owner
        .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Full, &mut roots)
        .unwrap();
    owner
        .refresh_map_update_candidate_semantics_after_collection(
            &domain.lease,
            44,
            &mut workspace,
            &roots,
            &[],
        )
        .unwrap();
    assert_eq!(workspace.semantic.hash_tasks, tasks);
    assert_eq!(workspace.semantic.hash_seen, seen);
    assert_eq!(workspace.semantic.scalar_cursor, scalar);
    let actual = loop {
        match resume(&owner, &mut workspace).unwrap() {
            PreparedMapUpdateCandidateSemanticProgress::Pending { work_charged: 1 } => {}
            PreparedMapUpdateCandidateSemanticProgress::NeedHashCapacity {
                work_charged: 0,
                ..
            } => workspace.try_reserve_pending_hash_capacity().unwrap(),
            PreparedMapUpdateCandidateSemanticProgress::ReadyHash { hash, .. } => break hash,
            other => panic!("activated rooted hash returned {other:?}"),
        }
    };
    let expected = selected
        .with_term_ref(|term| {
            crate::execution_word::persistent_map_store::semantic_hash_with(&term)
                .unwrap()
                .0
        })
        .unwrap();
    assert_eq!(actual, expected);
    owner.close();
}

#[test]
fn map_update_rooted_hash_streams_one_hybrid_overlay_transactionally() {
    let domain = Domain::new();
    let qualification = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&EtfTerm::Nil)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let capability = qualification.lexical_semantic_capability();
    let mut owner = RegionSetOwner::build(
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
            hamt_descriptors: vec![hybrid_hamt_descriptor_for_origin(&domain, 1, 1)]
                .into_boxed_slice(),
            descriptor_capacity: 2,
        },
    )
    .unwrap();
    let mut roots = vec![external_word(2)];
    let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
    let mut schedule_need_seen = false;
    let mut field_needs = 0_usize;
    let hash = loop {
        let progress = owner
            .start_or_resume_map_update_rooted_hash(
                &domain.lease,
                43,
                0,
                PreparedMapUpdateResidentRootSet::new(&roots, &[]),
                &mut workspace,
                &capability,
                1,
            )
            .unwrap();
        match progress {
            PreparedMapUpdateCandidateSemanticProgress::Pending { work_charged } => {
                assert_eq!(work_charged, 1);
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedHashCapacity {
                work_charged, ..
            } => {
                assert_eq!(work_charged, 0);
                workspace.try_reserve_pending_hash_capacity().unwrap();
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedBindingCapacity {
                work_charged,
                ..
            } => {
                assert_eq!(work_charged, 0);
                workspace.try_reserve_pending_binding_capacity().unwrap();
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedResidentIdentityCapacity {
                work_charged,
            } => {
                assert_eq!(work_charged, 0);
                workspace
                    .try_reserve_pending_resident_identity_capacity()
                    .unwrap();
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedHybridScheduleCapacity {
                work_charged,
            } => {
                assert_eq!(work_charged, 0);
                assert!(!schedule_need_seen);
                let repeated = owner
                    .start_or_resume_map_update_rooted_hash(
                        &domain.lease,
                        43,
                        0,
                        PreparedMapUpdateResidentRootSet::new(&roots, &[]),
                        &mut workspace,
                        &capability,
                        1,
                    )
                    .unwrap();
                assert!(matches!(
                    repeated,
                    PreparedMapUpdateCandidateSemanticProgress::NeedHybridScheduleCapacity {
                        work_charged: 0,
                    }
                ));
                workspace
                    .try_reserve_pending_hybrid_schedule_capacity()
                    .unwrap();
                schedule_need_seen = true;
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRoot {
                work_charged,
                need,
            } => {
                assert_eq!(work_charged, 0);
                assert_eq!(need.source_role(), 0);
                let repeated = owner
                    .start_or_resume_map_update_rooted_hash(
                        &domain.lease,
                        43,
                        0,
                        PreparedMapUpdateResidentRootSet::new(&roots, &[]),
                        &mut workspace,
                        &capability,
                        1,
                    )
                    .unwrap();
                let PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRoot {
                    work_charged: repeated_work,
                    need: repeated_need,
                } = repeated
                else {
                    panic!("an unfulfilled Hybrid field need must repeat")
                };
                assert_eq!(repeated_work, 0);
                assert!(repeated_need.matches(&need));
                if field_needs == 0 {
                    let hash_tasks = workspace.semantic.hash_tasks.clone();
                    let hash_seen = workspace.semantic.hash_seen.clone();
                    let hash_returned = workspace.semantic.hash_returned;
                    let scalar_cursor = workspace.semantic.scalar_cursor;
                    let schedule_state = workspace.map_schedules[0].hybrid().unwrap().state;
                    let schedule_entries =
                        workspace.map_schedules[0].hybrid().unwrap().entries.clone();
                    let old_origins =
                        Arc::clone(&owner.map_update_hamt_descriptor(roots[0]).unwrap().origins);
                    let lineage = Arc::clone(old_origins.lineage.as_ref().unwrap());
                    owner
                        .compact_stopped_roots(
                            &domain.lease,
                            RegionSetCollectionKind::Full,
                            &mut roots,
                        )
                        .unwrap();
                    let rewritten = owner.map_update_hamt_descriptor(roots[0]).unwrap();
                    assert!(!Arc::ptr_eq(&old_origins, &rewritten.origins));
                    assert!(Arc::ptr_eq(
                        &lineage,
                        rewritten.origins.lineage.as_ref().unwrap(),
                    ));
                    owner
                        .refresh_map_update_candidate_semantics_after_collection(
                            &domain.lease,
                            43,
                            &mut workspace,
                            &roots,
                            &[],
                        )
                        .unwrap();
                    assert_eq!(workspace.semantic.hash_tasks, hash_tasks);
                    assert_eq!(workspace.semantic.hash_seen, hash_seen);
                    assert_eq!(workspace.semantic.hash_returned, hash_returned);
                    assert_eq!(workspace.semantic.scalar_cursor, scalar_cursor);
                    assert_eq!(
                        workspace.map_schedules[0].hybrid().unwrap().state,
                        schedule_state
                    );
                    assert_eq!(
                        workspace.map_schedules[0].hybrid().unwrap().entries,
                        schedule_entries
                    );
                    assert!(workspace.expects_resident_semantic_root(&need));
                }
                let mut child = ExecutionWord::nil();
                owner
                    .fulfill_map_update_resident_semantic_root(
                        &domain.lease,
                        roots[need.source_role()],
                        43,
                        need.source_role(),
                        &need,
                        &mut child,
                    )
                    .unwrap();
                let role = roots.len();
                roots.push(child);
                workspace.bind_resident_semantic_root(&need, role).unwrap();
                field_needs += 1;
            }
            PreparedMapUpdateCandidateSemanticProgress::ReadyHash { work_charged, hash } => {
                assert!(work_charged <= 1);
                break hash;
            }
            other => panic!("Hybrid rooted hash returned {other:?}"),
        }
    };
    assert_ne!(hash, 0);
    assert!(schedule_need_seen);
    assert_eq!(field_needs, 2);
    let schedule = &workspace.map_schedules[0].hybrid().unwrap();
    assert_eq!(schedule.parent_role, 0);
    assert_eq!(
        schedule.state,
        PreparedMapUpdateHybridScheduleState::ReadyUnordered
    );
    assert_eq!(schedule.entries.len(), 2);
    assert!(matches!(
        schedule.entries[0],
        PreparedMapUpdateHybridScheduleEntry {
            checkpoint: PreparedMapUpdateHybridEntryCheckpoint::Base(_),
            key_role: None,
            value_role: None,
        }
    ));
    assert!(matches!(
        schedule.entries[1],
        PreparedMapUpdateHybridScheduleEntry {
            checkpoint: PreparedMapUpdateHybridEntryCheckpoint::Overlay(_),
            key_role: Some(1),
            value_role: Some(2),
        }
    ));
    owner
        .with_owner_term_ref(roots[0], |term| {
            assert_eq!(term.flat_copy_words(), Ok(8));
        })
        .unwrap();
    owner.close();
}

#[test]
fn map_update_hybrid_schedule_tracks_overlay_finality_once_per_entry() {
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

    let token = |slot, offset| ResidentMapOriginToken {
        word: ExecutionWord::external(ExternalKind::Boxed, slot, offset).unwrap(),
        generation: DescriptorSlotGeneration::INITIAL,
    };
    let mut overlay = ResidentMapOriginOverlay::empty();
    for (hash, slot) in [(11, 1), (12, 2)] {
        overlay = match overlay.map.insert(
            MapKeyHash64::from_raw(hash),
            token(slot, ResidentMapOriginDescriptor::KEY_OFFSET),
            token(slot, ResidentMapOriginDescriptor::VALUE_OFFSET),
            InsertPolicy::Put,
            &TokenSemantics,
            &mut (),
            &TokenIdentity,
        ) {
            Ok(mutation) => ResidentMapOriginOverlay::hybrid_for_test(mutation.map),
            Err(_) => panic!("a distinct Hybrid overlay entry must insert"),
        };
    }
    let domain = Domain::new();
    let store = persistent_store(&domain);
    let forest = Arc::new(PersistentSemanticForest::from_store(Arc::clone(&store)).unwrap());
    let descriptor = HamtDescriptor::relocated(
        store,
        HamtSemanticAuthority::Hybrid {
            plan: Arc::clone(forest.semantic_plan()),
        },
        Arc::new(overlay),
        BinaryLeaseGeneration::Young,
    );
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(ResidentDescriptorInput::MapOrigin(
                    ResidentMapOriginDescriptor::new([
                        ExecutionWord::small(8).unwrap(),
                        ExecutionWord::small(80).unwrap(),
                    ]),
                )),
                Some(ResidentDescriptorInput::MapOrigin(
                    ResidentMapOriginDescriptor::new([
                        ExecutionWord::small(9).unwrap(),
                        ExecutionWord::small(90).unwrap(),
                    ]),
                )),
            ]
            .into_boxed_slice(),
            hamt_descriptors: vec![FreshHamtDescriptorInput {
                slot_index: 2,
                descriptor: Some(descriptor),
            }]
            .into_boxed_slice(),
            descriptor_capacity: 3,
        },
    )
    .unwrap();
    let mut roots = vec![external_word(3)];
    let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
    assert!(matches!(
        workspace
            .step_hybrid_schedule(
                &owner,
                PreparedMapUpdateResidentRootSet::new(&roots, &[]),
                0,
                PreparedMapUpdateHybridScheduleMode::UnorderedHash,
                PreparedMapUpdateSemanticTaskTarget::Main,
            )
            .unwrap(),
        PreparedHybridScheduleStep::NeedCapacity
    ));
    workspace
        .try_reserve_pending_hybrid_schedule_capacity()
        .unwrap();
    assert!(matches!(
        workspace
            .step_hybrid_schedule(
                &owner,
                PreparedMapUpdateResidentRootSet::new(&roots, &[]),
                0,
                PreparedMapUpdateHybridScheduleMode::UnorderedHash,
                PreparedMapUpdateSemanticTaskTarget::Main,
            )
            .unwrap(),
        PreparedHybridScheduleStep::Advanced
    ));
    let discover_base = workspace.map_schedules[0].hybrid().unwrap().state;
    let discover_base_entries = workspace.map_schedules[0].hybrid().unwrap().entries.len();
    let old_origins = Arc::clone(&owner.map_update_hamt_descriptor(roots[0]).unwrap().origins);
    let lineage = Arc::clone(old_origins.lineage.as_ref().unwrap());
    owner
        .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Full, &mut roots)
        .unwrap();
    let rewritten = owner.map_update_hamt_descriptor(roots[0]).unwrap();
    assert!(!Arc::ptr_eq(&old_origins, &rewritten.origins));
    assert!(Arc::ptr_eq(
        &lineage,
        rewritten.origins.lineage.as_ref().unwrap(),
    ));
    owner
        .refresh_map_update_candidate_semantics_after_collection(
            &domain.lease,
            43,
            &mut workspace,
            &roots,
            &[],
        )
        .unwrap();
    assert_eq!(
        workspace.map_schedules[0].hybrid().unwrap().state,
        discover_base
    );
    assert_eq!(
        workspace.map_schedules[0].hybrid().unwrap().entries.len(),
        discover_base_entries
    );
    assert!(matches!(
        workspace
            .step_hybrid_schedule(
                &owner,
                PreparedMapUpdateResidentRootSet::new(&roots, &[]),
                0,
                PreparedMapUpdateHybridScheduleMode::UnorderedHash,
                PreparedMapUpdateSemanticTaskTarget::Main,
            )
            .unwrap(),
        PreparedHybridScheduleStep::Advanced
    ));
    assert!(matches!(
        workspace.map_schedules[0].hybrid().unwrap().state,
        PreparedMapUpdateHybridScheduleState::DiscoverOverlay {
            next: Some(_),
            visited: 1,
        }
    ));
    let discover_overlay = workspace.map_schedules[0].hybrid().unwrap().state;
    let discover_overlay_entries = workspace.map_schedules[0].hybrid().unwrap().entries.len();
    owner
        .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Full, &mut roots)
        .unwrap();
    owner
        .refresh_map_update_candidate_semantics_after_collection(
            &domain.lease,
            43,
            &mut workspace,
            &roots,
            &[],
        )
        .unwrap();
    assert_eq!(
        workspace.map_schedules[0].hybrid().unwrap().state,
        discover_overlay
    );
    assert_eq!(
        workspace.map_schedules[0].hybrid().unwrap().entries.len(),
        discover_overlay_entries
    );
    assert!(matches!(
        workspace
            .step_hybrid_schedule(
                &owner,
                PreparedMapUpdateResidentRootSet::new(&roots, &[]),
                0,
                PreparedMapUpdateHybridScheduleMode::UnorderedHash,
                PreparedMapUpdateSemanticTaskTarget::Main,
            )
            .unwrap(),
        PreparedHybridScheduleStep::Advanced
    ));
    assert!(matches!(
        workspace.map_schedules[0].hybrid().unwrap().state,
        PreparedMapUpdateHybridScheduleState::DiscoverOverlay {
            next: None,
            visited: 2,
        }
    ));
    assert!(matches!(
        workspace
            .step_hybrid_schedule(
                &owner,
                PreparedMapUpdateResidentRootSet::new(&roots, &[]),
                0,
                PreparedMapUpdateHybridScheduleMode::UnorderedHash,
                PreparedMapUpdateSemanticTaskTarget::Main,
            )
            .unwrap(),
        PreparedHybridScheduleStep::Ready
    ));
    assert_eq!(
        workspace.map_schedules[0].hybrid().unwrap().entries.len(),
        3
    );
    let ready = workspace.map_schedules[0].hybrid().unwrap().state;
    owner
        .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Full, &mut roots)
        .unwrap();
    owner
        .refresh_map_update_candidate_semantics_after_collection(
            &domain.lease,
            43,
            &mut workspace,
            &roots,
            &[],
        )
        .unwrap();
    assert_eq!(workspace.map_schedules[0].hybrid().unwrap().state, ready);
    assert_eq!(
        workspace.map_schedules[0].hybrid().unwrap().entries.len(),
        3
    );
    owner.close();
}

#[test]
fn fixed_ac_tab_atom_key_hash_matches_activated_lexical_hash() {
    let domain = Domain::new();
    let names = [
        Atom::known("env"),
        Atom::known("kernel"),
        Atom::known("connect_all"),
    ];
    let literal = EtfTerm::Tuple(names.iter().cloned().map(EtfTerm::Atom).collect());
    let activated = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&literal)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let selected = activated.select_role(&activated.roles()[0]).unwrap();
    let capability = activated.lexical_semantic_capability();
    let owner = RegionSetOwner::new_empty(&domain.lease).unwrap();
    let mut workspace = PreparedLexicalSemanticWorkspace::new();
    let lexical = loop {
        let progress = selected
            .with_term_ref(|term| {
                owner.start_or_resume_lexical_semantic_hash(
                    &mut workspace,
                    &capability,
                    PreparedLexicalSemanticOperandRef::Activated(&term),
                    1,
                )
            })
            .unwrap()
            .unwrap();
        match progress {
            PreparedLexicalSemanticWorkspaceProgress::Pending { .. } => {}
            PreparedLexicalSemanticWorkspaceProgress::NeedCapacity { .. } => {
                workspace.try_reserve_pending_hash_capacity().unwrap();
            }
            PreparedLexicalSemanticWorkspaceProgress::Ready {
                result: PreparedLexicalSemanticResult::Hash(hash),
                ..
            } => break hash,
            other => panic!("activated exact hash returned {other:?}"),
        }
    };
    assert_eq!(
        lexical,
        crate::exact_hash_atom_tuple3([&names[0], &names[1], &names[2]])
    );
    owner.close();

    for (right, charge) in [
        (Atom::known("kernel"), 11),
        (Atom::from_utf8(&[b'z'; 193]).unwrap(), 14),
    ] {
        let left = Atom::known("sticky");
        let pair_owner = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young: FreshDirectInput {
                    words: vec![
                        ObjectStorageWord::header(ObjectKind::Tuple, 2).unwrap(),
                        ObjectStorageWord::execution(
                            ExecutionWord::atom(atom_registry::intern_atom(&left).index()).unwrap(),
                        ),
                        ObjectStorageWord::execution(
                            ExecutionWord::atom(atom_registry::intern_atom(&right).index())
                                .unwrap(),
                        ),
                    ]
                    .into_boxed_slice(),
                    starts: vec![
                        DirectStartShape::Boxed,
                        DirectStartShape::Interior,
                        DirectStartShape::Interior,
                    ]
                    .into_boxed_slice(),
                    capacity: 3,
                },
                old: FreshDirectInput::empty(),
                resident_descriptors: Box::new([]),
                hamt_descriptors: Box::new([]),
                descriptor_capacity: 0,
            },
        )
        .unwrap();
        let word = LiveB5Source::open(&pair_owner)
            .unwrap()
            .direct_root_word(DirectSpace::Young, 0)
            .unwrap();
        let before = owner_projection_state(&pair_owner);
        let fast = pair_owner
            .with_owner_term_ref(word, |term| {
                assert_eq!(term.try_exact_hash_atom_pair(charge - 1).unwrap(), None);
                term.try_exact_hash_atom_pair(charge).unwrap().unwrap()
            })
            .unwrap();
        let mut workspace = PreparedLexicalSemanticWorkspace::new();
        let mut charged = 0;
        let normal = loop {
            match pair_owner
                .start_or_resume_lexical_semantic_hash(
                    &mut workspace,
                    &capability,
                    PreparedLexicalSemanticOperandRef::Resident(word),
                    1,
                )
                .unwrap()
            {
                PreparedLexicalSemanticWorkspaceProgress::Pending { work_charged } => {
                    charged += work_charged
                }
                PreparedLexicalSemanticWorkspaceProgress::NeedCapacity { work_charged, .. } => {
                    charged += work_charged;
                    workspace.try_reserve_pending_hash_capacity().unwrap();
                }
                PreparedLexicalSemanticWorkspaceProgress::Ready {
                    work_charged,
                    result: PreparedLexicalSemanticResult::Hash(hash),
                } => {
                    charged += work_charged;
                    break hash;
                }
                other => panic!("pair hash returned {other:?}"),
            }
        };
        assert_eq!(fast, (normal, charged));
        assert_eq!(charged, charge);
        assert_eq!(owner_projection_state(&pair_owner), before);
        pair_owner.close();
    }
}

#[test]
fn operand_local_exact_hash_matches_store_stream_and_repeats_capacity_need() {
    assert_eq!(
        validate_lexical_hash_object_arity(PreparedLexicalSemanticHashHeader::Map(2), 3,),
        Err(PreparedLexicalSemanticWorkspaceRejection::OwnerStorageMalformed),
        "a malformed map field count must never enter pair folding"
    );

    fn finish_resident(
        owner: &RegionSetOwner,
        capability: &crate::ActivatedModuleLiteralSemanticCapability<'_>,
        word: ExecutionWord,
        workspace: &mut PreparedLexicalSemanticWorkspace,
    ) -> u64 {
        loop {
            match owner
                .start_or_resume_lexical_semantic_hash(
                    workspace,
                    capability,
                    PreparedLexicalSemanticOperandRef::Resident(word),
                    1,
                )
                .unwrap()
            {
                PreparedLexicalSemanticWorkspaceProgress::Pending { work_charged } => {
                    assert_eq!(work_charged, 1);
                }
                PreparedLexicalSemanticWorkspaceProgress::NeedCapacity { work_charged, .. } => {
                    assert_eq!(work_charged, 0);
                    workspace.try_reserve_pending_hash_capacity().unwrap();
                }
                PreparedLexicalSemanticWorkspaceProgress::Ready {
                    result: PreparedLexicalSemanticResult::Hash(hash),
                    ..
                } => return hash,
                other => panic!("exact hash returned {other:?}"),
            }
        }
    }

    let domain = Domain::new();
    let qualification = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&EtfTerm::Nil)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let capability = qualification.lexical_semantic_capability();
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(big_int(
                    ResidentBigIntSign::Positive,
                    &[0x0123_4567_89ab_cdef, 0xfedc_ba98_7654_3210, 7],
                )),
                Some(ResidentDescriptorInput::FlatMap(
                    ResidentFlatMapDescriptor::new(
                        2,
                        FlatMapPhysicalOrder::CanonicalAtBuild,
                        vec![
                            ExecutionWord::small(1).unwrap(),
                            external_word(1),
                            ExecutionWord::small(10).unwrap(),
                            ExecutionWord::nil(),
                        ]
                        .into_boxed_slice(),
                    )
                    .unwrap(),
                )),
            ]
            .into_boxed_slice(),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 2,
        },
    )
    .unwrap();
    let map = external_word(2);
    let mut workspace = PreparedLexicalSemanticWorkspace::new();
    let first = owner
        .start_or_resume_lexical_semantic_hash(
            &mut workspace,
            &capability,
            PreparedLexicalSemanticOperandRef::Resident(map),
            1,
        )
        .unwrap();
    assert_eq!(
        first,
        PreparedLexicalSemanticWorkspaceProgress::NeedCapacity {
            work_charged: 0,
            required_tasks: 1,
            required_seen: 0,
        }
    );
    assert_eq!(
        owner
            .start_or_resume_lexical_semantic_hash(
                &mut workspace,
                &capability,
                PreparedLexicalSemanticOperandRef::Resident(map),
                1,
            )
            .unwrap(),
        first,
        "an unacknowledged hash capacity need must repeat unchanged"
    );
    workspace.try_reserve_pending_hash_capacity().unwrap();
    let actual = finish_resident(&owner, &capability, map, &mut workspace);
    let expected = owner
        .with_owner_term_ref(map, |term| term.exact_hash().unwrap())
        .unwrap();
    assert_eq!(actual, expected);

    let long_atom = Atom::from_utf8(&[b'z'; 193]).unwrap();
    let literal = EtfTerm::Tuple(vec![
        EtfTerm::Atom(long_atom),
        EtfTerm::BigInt(erly_etf::BigInt {
            sign: erly_etf::Sign::Negative,
            digits: vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 1],
        }),
        EtfTerm::Binary(Vec::new()),
        EtfTerm::Map(
            (0..33)
                .map(|value| (EtfTerm::SmallInteger(value), EtfTerm::SmallInteger(value)))
                .collect(),
        ),
    ]);
    let activated = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&literal)],
            crate::ModuleLiteralActivationIdentity::new(
                NonZeroU64::new(1).unwrap(),
                NonZeroU64::new(2).unwrap(),
            ),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let selected = activated.select_role(&activated.roles()[0]).unwrap();
    let activated_capability = activated.lexical_semantic_capability();
    let mut workspace = PreparedLexicalSemanticWorkspace::new();
    let actual = loop {
        let progress = selected
            .with_term_ref(|term| {
                owner.start_or_resume_lexical_semantic_hash(
                    &mut workspace,
                    &activated_capability,
                    PreparedLexicalSemanticOperandRef::Activated(&term),
                    1,
                )
            })
            .unwrap()
            .unwrap();
        match progress {
            PreparedLexicalSemanticWorkspaceProgress::Pending { work_charged } => {
                assert_eq!(work_charged, 1);
            }
            PreparedLexicalSemanticWorkspaceProgress::NeedCapacity { work_charged, .. } => {
                assert_eq!(work_charged, 0);
                workspace.try_reserve_pending_hash_capacity().unwrap();
            }
            PreparedLexicalSemanticWorkspaceProgress::Ready {
                result: PreparedLexicalSemanticResult::Hash(hash),
                ..
            } => break hash,
            other => panic!("activated exact hash returned {other:?}"),
        }
    };
    let expected = selected
        .with_term_ref(|term| {
            crate::execution_word::persistent_map_store::semantic_hash_with(&term)
                .unwrap()
                .0
        })
        .unwrap();
    assert_eq!(actual, expected);

    let mut publication_workspace = PreparedLexicalSemanticWorkspace::new();
    publication_workspace
        .try_reserve_hash_capacity(1, 0)
        .unwrap();
    loop {
        match owner
            .start_or_resume_lexical_semantic_hash(
                &mut publication_workspace,
                &capability,
                PreparedLexicalSemanticOperandRef::Resident(map),
                1,
            )
            .unwrap()
        {
            PreparedLexicalSemanticWorkspaceProgress::Pending { .. } => {}
            PreparedLexicalSemanticWorkspaceProgress::NeedCapacity { .. } => break,
            other => panic!("expected an active hash capacity need, got {other:?}"),
        }
    }
    owner.advance_scope_epoch_for_test(&domain.lease).unwrap();
    assert_eq!(
        owner.start_or_resume_lexical_semantic_hash(
            &mut publication_workspace,
            &capability,
            PreparedLexicalSemanticOperandRef::Resident(map),
            1,
        ),
        Err(PreparedLexicalSemanticWorkspaceFailure {
            rejection: PreparedLexicalSemanticWorkspaceRejection::PublicationChanged,
            work_charged: 0,
        }),
        "an active capacity need cannot bypass publication revalidation"
    );
    owner.close();

    let malformed = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![Some(ResidentDescriptorInput::FlatMap(
                ResidentFlatMapDescriptor::new(
                    1,
                    FlatMapPhysicalOrder::RetainedLifecycleOrder,
                    vec![ExecutionWord::small(1).unwrap(), ExecutionWord::nil()].into_boxed_slice(),
                )
                .unwrap(),
            ))]
            .into_boxed_slice(),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 1,
        },
    )
    .unwrap();
    let mut malformed_workspace = PreparedLexicalSemanticWorkspace::new();
    malformed_workspace.try_reserve_hash_capacity(1, 1).unwrap();
    loop {
        match malformed.start_or_resume_lexical_semantic_hash(
            &mut malformed_workspace,
            &capability,
            PreparedLexicalSemanticOperandRef::Resident(external_word(1)),
            1,
        ) {
            Ok(PreparedLexicalSemanticWorkspaceProgress::Pending { work_charged: 1 }) => {}
            Err(failure) => {
                assert_eq!(
                    failure,
                    PreparedLexicalSemanticWorkspaceFailure {
                        rejection: PreparedLexicalSemanticWorkspaceRejection::OwnerStorageMalformed,
                        work_charged: 1,
                    },
                    "the rejecting semantic step is charged exactly once"
                );
                break;
            }
            other => panic!("malformed hash returned {other:?}"),
        }
    }
    malformed.close();
}

#[test]
fn operand_local_equivalent_equality_coerces_values_but_not_map_keys() {
    fn activate(
        domain: &Domain,
        literal: &EtfTerm,
        generation: u64,
    ) -> crate::ActivatedModuleLiteralCohort {
        domain
            .lease
            .activate_module_literal_image(
                &[ModuleLiteralInput::etf(literal)],
                crate::ModuleLiteralActivationIdentity::new(
                    NonZeroU64::new(1).unwrap(),
                    NonZeroU64::new(generation).unwrap(),
                ),
                |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
            )
            .unwrap()
    }

    fn finish(
        owner: &RegionSetOwner,
        resident: ExecutionWord,
        cohort: &crate::ActivatedModuleLiteralCohort,
    ) -> bool {
        let mut workspace = PreparedLexicalSemanticWorkspace::new();
        workspace.try_reserve_pair_capacity(16, 8).unwrap();
        loop {
            match resume_activated_equality(
                owner,
                &mut workspace,
                resident,
                cohort,
                PreparedLexicalSemanticPurpose::EquivalentEquality,
                2,
            )
            .unwrap()
            {
                PreparedLexicalSemanticWorkspaceProgress::Pending { .. } => {}
                PreparedLexicalSemanticWorkspaceProgress::NeedCapacity { .. } => {
                    workspace.try_reserve_pending_pair_capacity().unwrap();
                }
                PreparedLexicalSemanticWorkspaceProgress::Ready {
                    result: PreparedLexicalSemanticResult::Equality(equal),
                    ..
                } => return equal,
                PreparedLexicalSemanticWorkspaceProgress::Ready { result, .. } => {
                    panic!("equivalent equality returned {result:?}")
                }
            }
        }
    }

    let domain = Domain::new();
    let float = EtfTerm::Float(erly_etf::EtfFloat::try_from(1.0).unwrap());
    let float_cohort = activate(&domain, &float, 1);
    let empty = RegionSetOwner::build_empty(&domain.lease).unwrap();
    assert!(finish(
        &empty,
        ExecutionWord::small(1).unwrap(),
        &float_cohort,
    ));
    empty.close();

    let resident = ExecutionWord::external(ExternalKind::Boxed, 1, 0).unwrap();
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![Some(ResidentDescriptorInput::FlatMap(
                ResidentFlatMapDescriptor::new(
                    1,
                    FlatMapPhysicalOrder::CanonicalAtBuild,
                    vec![
                        ExecutionWord::small(1).unwrap(),
                        ExecutionWord::small(1).unwrap(),
                    ]
                    .into_boxed_slice(),
                )
                .unwrap(),
            ))]
            .into_boxed_slice(),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 1,
        },
    )
    .unwrap();
    let equal_value = EtfTerm::Map(vec![(EtfTerm::SmallInteger(1), float.clone())]);
    let unlike_key = EtfTerm::Map(vec![(float, EtfTerm::SmallInteger(1))]);
    let equal_value = activate(&domain, &equal_value, 2);
    let unlike_key = activate(&domain, &unlike_key, 3);
    assert!(finish(&owner, resident, &equal_value));
    assert!(!finish(&owner, resident, &unlike_key));
    owner.close();
}

#[test]
fn operand_local_map_membership_is_bounded_exact_and_storage_independent() {
    fn activate(
        domain: &Domain,
        literal: &EtfTerm,
        generation: u64,
    ) -> crate::ActivatedModuleLiteralCohort {
        domain
            .lease
            .activate_module_literal_image(
                &[ModuleLiteralInput::etf(literal)],
                crate::ModuleLiteralActivationIdentity::new(
                    NonZeroU64::new(1).unwrap(),
                    NonZeroU64::new(generation).unwrap(),
                ),
                |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
            )
            .unwrap()
    }

    fn finish_resident_map(
        owner: &RegionSetOwner,
        map: ExecutionWord,
        key: &crate::ActivatedModuleLiteralCohort,
    ) -> (bool, usize) {
        let mut workspace = PreparedLexicalSemanticWorkspace::new();
        workspace.try_reserve_pair_capacity(1, 0).unwrap();
        let mut charged = 0usize;
        loop {
            match resume_activated_equality(
                owner,
                &mut workspace,
                map,
                key,
                PreparedLexicalSemanticPurpose::MapMembership,
                1,
            )
            .unwrap()
            {
                PreparedLexicalSemanticWorkspaceProgress::Pending { work_charged } => {
                    assert_eq!(work_charged, 1);
                    charged += work_charged;
                }
                PreparedLexicalSemanticWorkspaceProgress::NeedCapacity { work_charged, .. } => {
                    assert!(work_charged <= 1);
                    charged += work_charged;
                    workspace.try_reserve_pending_pair_capacity().unwrap();
                }
                PreparedLexicalSemanticWorkspaceProgress::Ready {
                    work_charged,
                    result: PreparedLexicalSemanticResult::Membership(selected),
                } => return (selected.is_some(), charged + work_charged),
                PreparedLexicalSemanticWorkspaceProgress::Ready { result, .. } => {
                    panic!("map membership returned {result:?}")
                }
            }
        }
    }

    fn finish_activated_map(
        owner: &RegionSetOwner,
        map: &crate::ActivatedModuleLiteralCohort,
        key: ExecutionWord,
    ) -> bool {
        let mut workspace = PreparedLexicalSemanticWorkspace::new();
        workspace.try_reserve_pair_capacity(1, 0).unwrap();
        loop {
            let role = map.roles().first().expect("the fixture has one role");
            let selected = map
                .select_role(role)
                .expect("the role belongs to its exact cohort");
            let capability = map.lexical_semantic_capability();
            match selected
                .with_term_ref(|activated_map| {
                    owner.start_or_resume_lexical_semantic_pair(
                        &mut workspace,
                        &capability,
                        PreparedLexicalSemanticPurpose::MapMembership,
                        PreparedLexicalSemanticOperandRef::Activated(&activated_map),
                        PreparedLexicalSemanticOperandRef::Resident(key),
                        1,
                    )
                })
                .expect("the activated map projects through its prepared forest")
                .unwrap()
            {
                PreparedLexicalSemanticWorkspaceProgress::Pending { work_charged } => {
                    assert_eq!(work_charged, 1);
                }
                PreparedLexicalSemanticWorkspaceProgress::NeedCapacity { work_charged, .. } => {
                    assert!(work_charged <= 1);
                    workspace.try_reserve_pending_pair_capacity().unwrap();
                }
                PreparedLexicalSemanticWorkspaceProgress::Ready {
                    result: PreparedLexicalSemanticResult::Membership(selected),
                    ..
                } => return selected.is_some(),
                PreparedLexicalSemanticWorkspaceProgress::Ready { result, .. } => {
                    panic!("map membership returned {result:?}")
                }
            }
        }
    }

    let domain = Domain::new();
    let flat_owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![Some(ResidentDescriptorInput::FlatMap(
                ResidentFlatMapDescriptor::new(
                    2,
                    FlatMapPhysicalOrder::CanonicalAtBuild,
                    vec![
                        ExecutionWord::small(1).unwrap(),
                        ExecutionWord::small(10).unwrap(),
                        ExecutionWord::small(2).unwrap(),
                        ExecutionWord::small(20).unwrap(),
                    ]
                    .into_boxed_slice(),
                )
                .unwrap(),
            ))]
            .into_boxed_slice(),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 1,
        },
    )
    .unwrap();
    let flat = external_word(1);
    let activated_two = activate(&domain, &EtfTerm::SmallInteger(2), 1);
    let activated_float_two = activate(
        &domain,
        &EtfTerm::Float(erly_etf::EtfFloat::try_from(2.0).unwrap()),
        2,
    );
    assert!(finish_resident_map(&flat_owner, flat, &activated_two).0);
    assert!(
        !finish_resident_map(&flat_owner, flat, &activated_float_two).0,
        "map keys use exact equality"
    );
    flat_owner.close();

    let pairs = (0..40)
        .map(|value| (persistent_small(value), persistent_small(value * 10)))
        .collect();
    let store =
        Arc::new(PersistentMapStore::from_hamt_pairs_last_wins(domain.vm.clone(), pairs).unwrap());
    let hamt_owner = RegionSetOwner::build(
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
    let activated_last = activate(&domain, &EtfTerm::SmallInteger(39), 3);
    let activated_missing = activate(&domain, &EtfTerm::SmallInteger(99), 4);
    let (found, found_work) = finish_resident_map(&hamt_owner, external_word(1), &activated_last);
    assert!(found);
    let (missing, missing_work) =
        finish_resident_map(&hamt_owner, external_word(1), &activated_missing);
    assert!(!missing);
    assert!(
        found_work <= 40 * 8,
        "bounded membership charged {found_work}"
    );
    assert!(
        missing_work <= 40 * 8,
        "bounded membership charged {missing_work}"
    );
    hamt_owner.close();

    let activated_flat = activate(
        &domain,
        &EtfTerm::Map(vec![
            (EtfTerm::SmallInteger(4), EtfTerm::SmallInteger(40)),
            (EtfTerm::SmallInteger(7), EtfTerm::SmallInteger(70)),
        ]),
        5,
    );
    let empty = RegionSetOwner::build_empty(&domain.lease).unwrap();
    assert!(finish_activated_map(
        &empty,
        &activated_flat,
        ExecutionWord::small(7).unwrap(),
    ));
    assert!(!finish_activated_map(
        &empty,
        &activated_flat,
        ExecutionWord::small(8).unwrap(),
    ));
    empty.close();
}

#[test]
fn flat_tuple_lookup_keeps_selection_receipt_and_resumes_small_budgets() {
    let domain = Domain::new();
    let qualification = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&EtfTerm::Nil)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let capability = qualification.lexical_semantic_capability();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let tag = builder.atom(Atom::known("b_var"))?;
        let name = builder.small(17)?;
        let candidate = builder.tuple(&[tag, name])?;
        let query = builder.tuple(&[tag, name])?;
        let value = builder.small(83)?;
        let map = builder.canonical_map(
            &[(candidate, value)],
            CanonicalMapBuildBudget::new(1, 1, 100_000, MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES),
        )?;
        let output = builder.tuple(&[map, query])?;
        builder.select_result(output)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let commit = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap();
    let roots = owner
        .with_term_ref(&domain.lease, commit.exported_root, |term| {
            [
                term.tuple_element_word(0).unwrap().unwrap(),
                term.tuple_element_word(1).unwrap().unwrap(),
            ]
        })
        .unwrap();
    for (purpose, budget) in [
        (PreparedLexicalSemanticPurpose::GetMapElements, 64),
        (PreparedLexicalSemanticPurpose::GetMapElements, 1),
        (PreparedLexicalSemanticPurpose::MapMembership, 64),
        (PreparedLexicalSemanticPurpose::MapMembership, 1),
    ] {
        let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
        let mut semantic_roots = Vec::new();
        let mut admitted = 0;
        let mut ready = false;
        for _ in 0..128 {
            use PreparedMapUpdateCandidateSemanticProgress as Progress;
            let progress = owner
                .start_or_resume_map_update_semantic_pair(
                    &domain.lease,
                    91,
                    &mut workspace,
                    PreparedMapUpdateResidentRootSet::new(&roots, &semantic_roots),
                    &capability,
                    purpose,
                    PreparedLexicalSemanticOperandRef::Resident(roots[0]),
                    Some(0),
                    None,
                    PreparedLexicalSemanticOperandRef::Resident(roots[1]),
                    Some(1),
                    None,
                    budget,
                )
                .unwrap();
            match progress {
                Progress::Pending { work_charged } => assert!(work_charged <= budget),
                Progress::NeedPairCapacity { .. } => {
                    workspace.try_reserve_pending_pair_capacity().unwrap()
                }
                Progress::NeedResidentIdentityCapacity { .. } => workspace
                    .try_reserve_pending_resident_identity_capacity()
                    .unwrap(),
                Progress::NeedResidentSemanticRoot { need, work_charged } => {
                    assert!(work_charged <= budget);
                    let source = PreparedMapUpdateResidentRootSet::new(&roots, &semantic_roots)
                        .word(need.source_role())
                        .unwrap();
                    let mut child = ExecutionWord::nil();
                    owner
                        .fulfill_map_update_resident_semantic_root(
                            &domain.lease,
                            source,
                            91,
                            need.source_role(),
                            &need,
                            &mut child,
                        )
                        .unwrap();
                    let role = roots.len() + semantic_roots.len();
                    semantic_roots.push(child);
                    workspace.bind_resident_semantic_root(&need, role).unwrap();
                    admitted += 1;
                }
                Progress::RetireDuplicateResidentRoot { duplicate_role, .. } => {
                    assert_eq!(duplicate_role + 1, roots.len() + semantic_roots.len());
                    semantic_roots.pop();
                }
                Progress::ReadyMembership {
                    selected,
                    work_charged,
                } => {
                    assert_eq!(selected, Some(0));
                    assert!(work_charged <= budget);
                    ready = true;
                    break;
                }
                other => panic!("tuple lookup returned {other:?}"),
            }
        }
        assert!(ready);
        assert_eq!(
            admitted, 1,
            "the direct Flat keys tuple needs one retained candidate root"
        );
        if purpose == PreparedLexicalSemanticPurpose::MapMembership {
            continue;
        }
        let selected = owner
            .finish_map_update_get_map_elements_selection(
                &domain.lease,
                91,
                &mut workspace,
                PreparedMapUpdateResidentRootSet::new(&roots, &semantic_roots),
                &capability,
                PreparedLexicalSemanticOperandRef::Resident(roots[0]),
                Some(0),
                None,
            )
            .unwrap();
        let words =
            match owner.try_install_resident_get_map_elements_selection(&domain.lease, selected) {
                Ok(Ok(words)) => words,
                _ => panic!("resident selection must retain its exact value pin"),
            };
        assert_eq!(words.as_ref(), &[ExecutionWord::small(83).unwrap()]);
    }
    owner.close();
}

#[test]
fn flat_immediate_lookup_retains_mixed_key_cursor_and_value_receipt() {
    let domain = Domain::new();
    let qualification = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&EtfTerm::Nil)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let capability = qualification.lexical_semantic_capability();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let small = builder.small(1)?;
        let big = builder.bigint(NumBigInt::from(1_u8) << 100)?;
        let atom = builder.atom(Atom::known("b_var"))?;
        let selected_value = builder.small(83)?;
        let map = builder.canonical_map(
            &[(small, small), (big, small), (atom, selected_value)],
            CanonicalMapBuildBudget::new(3, 8, 100_000, MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES),
        )?;
        let output = builder.tuple(&[map, atom])?;
        builder.select_result(output)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let commit = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap();
    let roots = owner
        .with_term_ref(&domain.lease, commit.exported_root, |term| {
            [
                term.tuple_element_word(0).unwrap().unwrap(),
                term.tuple_element_word(1).unwrap().unwrap(),
            ]
        })
        .unwrap();
    for (purpose, budget) in [
        (PreparedLexicalSemanticPurpose::MapMembership, 1),
        (PreparedLexicalSemanticPurpose::GetMapElements, 1),
        (PreparedLexicalSemanticPurpose::GetMapElements, 64),
    ] {
        let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
        let mut semantic_roots = Vec::new();
        let mut selected = None;
        for _ in 0..128 {
            use PreparedMapUpdateCandidateSemanticProgress as Progress;
            let progress = owner
                .start_or_resume_map_update_semantic_pair(
                    &domain.lease,
                    92,
                    &mut workspace,
                    PreparedMapUpdateResidentRootSet::new(&roots, &semantic_roots),
                    &capability,
                    purpose,
                    PreparedLexicalSemanticOperandRef::Resident(roots[0]),
                    Some(0),
                    None,
                    PreparedLexicalSemanticOperandRef::Resident(roots[1]),
                    Some(1),
                    None,
                    budget,
                )
                .unwrap();
            match progress {
                Progress::Pending { work_charged } => assert!(work_charged <= budget),
                Progress::NeedPairCapacity { .. } => {
                    workspace.try_reserve_pending_pair_capacity().unwrap()
                }
                Progress::NeedResidentIdentityCapacity { .. } => workspace
                    .try_reserve_pending_resident_identity_capacity()
                    .unwrap(),
                Progress::NeedResidentSemanticRoot { need, work_charged } => {
                    assert!(work_charged <= budget);
                    let source = PreparedMapUpdateResidentRootSet::new(&roots, &semantic_roots)
                        .word(need.source_role())
                        .unwrap();
                    let mut child = ExecutionWord::nil();
                    owner
                        .fulfill_map_update_resident_semantic_root(
                            &domain.lease,
                            source,
                            92,
                            need.source_role(),
                            &need,
                            &mut child,
                        )
                        .unwrap();
                    let role = roots.len() + semantic_roots.len();
                    semantic_roots.push(child);
                    workspace.bind_resident_semantic_root(&need, role).unwrap();
                }
                Progress::RetireDuplicateResidentRoot { duplicate_role, .. } => {
                    assert_eq!(duplicate_role + 1, roots.len() + semantic_roots.len());
                    semantic_roots.pop();
                }
                Progress::ReadyMembership {
                    selected: candidate,
                    work_charged,
                } => {
                    assert!(work_charged <= budget);
                    selected = candidate;
                    break;
                }
                other => panic!("immediate lookup returned {other:?}"),
            }
        }
        assert_eq!(selected, Some(2));
        if purpose == PreparedLexicalSemanticPurpose::MapMembership {
            continue;
        }
        let selected = owner
            .finish_map_update_get_map_elements_selection(
                &domain.lease,
                92,
                &mut workspace,
                PreparedMapUpdateResidentRootSet::new(&roots, &semantic_roots),
                &capability,
                PreparedLexicalSemanticOperandRef::Resident(roots[0]),
                Some(0),
                None,
            )
            .unwrap();
        let words =
            match owner.try_install_resident_get_map_elements_selection(&domain.lease, selected) {
                Ok(Ok(words)) => words,
                _ => panic!("resident selection must retain its exact value pin"),
            };
        assert_eq!(words.as_ref(), &[ExecutionWord::small(83).unwrap()]);
    }
    owner.close();
}

#[test]
fn get_map_elements_selection_keeps_pins_private_and_installs_one_cohort() {
    eprintln!(
        "metadata={} inline_match={} selection_live={} selection_inert={} lexical_live={} lexical_inert={} candidate_live={} candidate_inert={} boxed_task_field={}",
        size_of::<PreparedGetMapElementsMatchedValue>(),
        size_of::<Option<PreparedGetMapElementsMatchedValue>>(),
        size_of::<PreparedGetMapElementsSelection<Seated>>(),
        size_of::<PreparedGetMapElementsSelection<Detached>>(),
        size_of::<PreparedLexicalSemanticWorkspace>(),
        size_of::<PreparedLexicalSemanticWorkspaceTransfer>(),
        size_of::<PreparedMapUpdateCandidateSemanticWorkspace>(),
        size_of::<PreparedMapUpdateCandidateSemanticWorkspaceTransfer>(),
        size_of::<Option<Box<[PreparedLexicalSemanticWorkspace; 1]>>>()
    );

    fn select_resident(
        owner: &RegionSetOwner,
        map: ExecutionWord,
        literal: &crate::ActivatedModuleLiteralCohort,
    ) -> PreparedGetMapElementsSelectionBatch {
        let mut workspace = PreparedLexicalSemanticWorkspace::new();
        workspace.try_reserve_pair_capacity(4, 2).unwrap();
        workspace
            .begin_instruction_barrier(9, PreparedLexicalSemanticPurpose::GetMapElements)
            .unwrap();
        workspace.begin_get_map_elements_selection(1).unwrap();
        assert_eq!(workspace.begin_operand_sequence(1).unwrap(), 0);
        loop {
            let role = literal.roles().first().expect("the fixture has one key");
            let selected = literal.select_role(role).unwrap();
            let capability = literal.lexical_semantic_capability();
            let progress = selected
                .with_term_ref(|key| {
                    owner.start_or_resume_lexical_semantic_pair(
                        &mut workspace,
                        &capability,
                        PreparedLexicalSemanticPurpose::GetMapElements,
                        PreparedLexicalSemanticOperandRef::Resident(map),
                        PreparedLexicalSemanticOperandRef::Activated(&key),
                        2,
                    )
                })
                .unwrap()
                .unwrap();
            match progress {
                PreparedLexicalSemanticWorkspaceProgress::Pending { .. } => {}
                PreparedLexicalSemanticWorkspaceProgress::NeedCapacity { .. } => {
                    workspace.try_reserve_pending_pair_capacity().unwrap();
                }
                PreparedLexicalSemanticWorkspaceProgress::Ready {
                    result: PreparedLexicalSemanticResult::Membership(Some(1)),
                    ..
                } => break,
                other => panic!("GetMapElements selection returned {other:?}"),
            }
        }
        assert!(workspace.advance_operand_sequence().unwrap());
        let selected = owner
            .finish_get_map_elements_selection(
                &mut workspace,
                &literal.lexical_semantic_capability(),
                PreparedLexicalSemanticOperandRef::Resident(map),
            )
            .unwrap();
        workspace.finish_instruction_barrier();
        selected
    }

    fn routed_lookup(
        owner: &mut RegionSetOwner,
        domain: &Domain,
        map: &mut ExecutionWord,
        key: u8,
        collect_pending: bool,
        compound_key: Option<ExecutionWord>,
    ) -> Option<i64> {
        let qualification = domain
            .lease
            .activate_module_literal_image(
                &[ModuleLiteralInput::etf(&EtfTerm::Nil)],
                module_literal_activation_identity(),
                |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
            )
            .unwrap();
        let capability = qualification.lexical_semantic_capability();
        let mut roots = vec![
            *map,
            compound_key.unwrap_or_else(|| ExecutionWord::small(i64::from(key)).unwrap()),
        ];
        let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
        let mut collected = false;
        let mut found = None;
        let mut overlay_admitted = false;
        let mut duplicate_retired = false;
        for _ in 0..4096 {
            use PreparedMapUpdateCandidateSemanticProgress as Progress;
            let progress = owner
                .start_or_resume_map_update_semantic_pair(
                    &domain.lease,
                    91,
                    &mut workspace,
                    PreparedMapUpdateResidentRootSet::new(&roots, &[]),
                    &capability,
                    PreparedLexicalSemanticPurpose::GetMapElements,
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
                Progress::Pending { work_charged } => {
                    assert!(work_charged <= 1);
                    let collision = workspace.routed_lookup.as_ref().and_then(|query| {
                        let PreparedRoutedMapLookupStage::Collision { hash, candidate } =
                            query.stage
                        else {
                            return None;
                        };
                        Some((
                            hash,
                            candidate,
                            query.generation,
                            query.map_role,
                            query.key,
                            query.purpose,
                            query.candidate_role,
                        ))
                    });
                    if collect_pending
                        && !collected
                        && let Some(before) = collision
                    {
                        owner
                            .compact_stopped_roots(
                                &domain.lease,
                                RegionSetCollectionKind::Full,
                                &mut roots,
                            )
                            .unwrap();
                        owner
                            .refresh_map_update_candidate_semantics_after_collection(
                                &domain.lease,
                                91,
                                &mut workspace,
                                &roots,
                                &[],
                            )
                            .unwrap();
                        let query = workspace
                            .routed_lookup
                            .as_ref()
                            .expect("collection retains the exact lookup");
                        let PreparedRoutedMapLookupStage::Collision { hash, candidate } =
                            query.stage
                        else {
                            panic!("collection cannot restart the hash phase");
                        };
                        assert_eq!(
                            (
                                hash,
                                candidate,
                                query.generation,
                                query.map_role,
                                query.key,
                                query.purpose,
                                query.candidate_role
                            ),
                            before
                        );
                        collected = true;
                    }
                }
                Progress::NeedPairCapacity { .. } => {
                    workspace.try_reserve_pending_pair_capacity().unwrap()
                }
                Progress::NeedHashCapacity { .. } => {
                    workspace.try_reserve_pending_hash_capacity().unwrap()
                }
                Progress::NeedBindingCapacity { .. } => {
                    workspace.try_reserve_pending_binding_capacity().unwrap()
                }
                Progress::NeedResidentIdentityCapacity { .. } => workspace
                    .try_reserve_pending_resident_identity_capacity()
                    .unwrap(),
                Progress::NeedHybridScheduleCapacity { .. } => workspace
                    .try_reserve_pending_hybrid_schedule_capacity()
                    .unwrap(),
                Progress::NeedResidentSemanticRoot { need, .. } => {
                    if need.is_overlay_candidate() {
                        overlay_admitted = true;
                    }
                    let mut child = ExecutionWord::nil();
                    owner
                        .fulfill_lexical_map_update_resident_semantic_root(
                            &domain.lease,
                            &capability,
                            roots[need.source_role()],
                            91,
                            need.source_role(),
                            &need,
                            &mut child,
                        )
                        .unwrap();
                    let role = roots.len();
                    roots.push(child);
                    workspace.bind_resident_semantic_root(&need, role).unwrap();
                }
                Progress::RetireDuplicateResidentRoot { duplicate_role, .. } => {
                    assert_eq!(duplicate_role + 1, roots.len());
                    roots.pop();
                    duplicate_retired = true;
                }
                Progress::ReadyRoutedMembership {
                    found: matched,
                    work_charged,
                } => {
                    assert!(work_charged <= 1);
                    found = Some(matched);
                    break;
                }
                other => panic!("outer HAMT query must use routed completion: {other:?}"),
            }
        }
        let found = found.expect("one routed lookup remains bounded");
        if compound_key.is_some() {
            assert!(
                overlay_admitted,
                "a compound overlay key admits its exact resident root"
            );
            assert!(
                duplicate_retired,
                "the admitted key alias retires its duplicate role"
            );
        }
        if collect_pending && matches!(key, 1 | 2) {
            assert!(
                collected,
                "a present candidate survives collection while its collision route is retained"
            );
        }
        if found && collect_pending {
            let query = workspace
                .routed_lookup
                .as_ref()
                .expect("a match retains its route until selection");
            let PreparedRoutedMapLookupStage::Matched { hash, candidate } = query.stage else {
                panic!("a found key retains the matched phase");
            };
            let before = (
                hash,
                candidate,
                query.generation,
                query.map_role,
                query.key,
                query.purpose,
                query.candidate_role,
            );
            owner
                .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Full, &mut roots)
                .unwrap();
            owner
                .refresh_map_update_candidate_semantics_after_collection(
                    &domain.lease,
                    91,
                    &mut workspace,
                    &roots,
                    &[],
                )
                .unwrap();
            let query = workspace
                .routed_lookup
                .as_ref()
                .expect("collection retains the matched route");
            let PreparedRoutedMapLookupStage::Matched { hash, candidate } = query.stage else {
                panic!("matched collection cannot restart lookup");
            };
            assert_eq!(
                (
                    hash,
                    candidate,
                    query.generation,
                    query.map_role,
                    query.key,
                    query.purpose,
                    query.candidate_role
                ),
                before
            );
            assert!(
                workspace
                    .resident_publication
                    .as_ref()
                    .expect("matched selection retains publication qualification")
                    .same_publication(&owner.root_scan_identity(&domain.lease).unwrap())
            );
        }
        *map = roots[0];
        if !found {
            return None;
        }
        let selected = owner
            .finish_map_update_get_map_elements_selection(
                &domain.lease,
                91,
                &mut workspace,
                PreparedMapUpdateResidentRootSet::new(&roots, &[]),
                &capability,
                PreparedLexicalSemanticOperandRef::Resident(roots[0]),
                Some(0),
                None,
            )
            .unwrap();
        assert_eq!(selected.len(), 1);
        assert!(selected.matches_activated_qualification(&capability));
        let before = owner_projection_state(owner);
        let words = match owner
            .try_install_resident_get_map_elements_selection(&domain.lease, selected)
        {
            Ok(Ok(words)) => {
                assert_eq!(
                    key, 1,
                    "the resident override uses the nonmoving selection path"
                );
                assert_eq!(owner_projection_state(owner), before);
                words
            }
            Ok(Err(selected)) => {
                assert_eq!(
                    key, 2,
                    "the Store base value retains its imported selection"
                );
                let complete_root_count = roots.len();
                let commit = owner
                    .install_get_map_elements_selection(
                        &domain.lease,
                        complete_root_count,
                        roots.iter().copied(),
                        selected,
                        |atom| {
                            Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom))
                        },
                        RegionSetFragmentInstallVHeapBase::default(),
                    )
                    .unwrap();
                let rewritten = commit
                    .rewritten_existing_roots
                    .as_ref()
                    .expect("the complete import rewrites every admitted root");
                assert_eq!(rewritten.len(), complete_root_count);
                *map = rewritten[0];
                assert_eq!(commit.exported_roots.len(), 1);
                commit.exported_roots
            }
            Err(_) => panic!("the qualified routed selection cannot be rejected"),
        };
        let DecodedExecutionWord::Small(value) = words[0].decode().unwrap() else {
            panic!("the exact query value is a scalar");
        };
        Some(value)
    }

    let domain = Domain::new();
    let key = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&EtfTerm::SmallInteger(2))],
            crate::ModuleLiteralActivationIdentity::new(
                NonZeroU64::new(1).unwrap(),
                NonZeroU64::new(1).unwrap(),
            ),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![Some(ResidentDescriptorInput::FlatMap(
                ResidentFlatMapDescriptor::new(
                    2,
                    FlatMapPhysicalOrder::CanonicalAtBuild,
                    vec![
                        ExecutionWord::small(1).unwrap(),
                        ExecutionWord::small(10).unwrap(),
                        ExecutionWord::small(2).unwrap(),
                        ExecutionWord::small(20).unwrap(),
                    ]
                    .into_boxed_slice(),
                )
                .unwrap(),
            ))]
            .into_boxed_slice(),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 1,
        },
    )
    .unwrap();
    let map = external_word(1);
    let dropped = select_resident(&owner, map, &key);
    drop(dropped);
    assert_eq!(
        owner
            .with_owner_term_ref(map, |term| term.bounded_structural_len(0))
            .unwrap()
            .unwrap(),
        2,
        "dropping an unpublished selection retires its pin without changing the source"
    );

    let rejected = select_resident(&owner, map, &key);
    let failure = owner
        .install_get_map_elements_selection(
            &domain.lease,
            2,
            [map].into_iter(),
            rejected,
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap_err();
    assert!(matches!(
        failure.rejection,
        RegionSetPersistentMapPairRejection::Root { index: 2, .. }
    ));
    assert_eq!(
        owner
            .with_owner_term_ref(map, |term| term.bounded_structural_len(0))
            .unwrap()
            .unwrap(),
        2,
        "cardinality rejection leaves the published map intact"
    );

    let before = owner_projection_state(&owner);
    let foreign = Domain::new();
    let selected = select_resident(&owner, map, &key);
    let (selected, failure) =
        match owner.try_install_resident_get_map_elements_selection(&foreign.lease, selected) {
            Err(failure) => failure,
            _ => panic!("a foreign VM cannot publish resident selection words"),
        };
    assert!(matches!(
        failure.rejection,
        RegionSetPersistentMapPairRejection::TermDomain(_)
    ));
    assert_eq!(owner_projection_state(&owner), before);
    let words = match owner.try_install_resident_get_map_elements_selection(&domain.lease, selected)
    {
        Ok(Ok(words)) => words,
        _ => panic!("same-publication resident selection publishes without movement"),
    };
    assert_eq!(words[0].decode().unwrap(), DecodedExecutionWord::Small(20));
    assert_eq!(owner_projection_state(&owner), before);
    let stale = select_resident(&owner, map, &key);
    let selected = select_resident(&owner, map, &key);
    assert_eq!(selected.len(), 1);
    assert!(selected.matches_activated_qualification(&key.lexical_semantic_capability()));
    let commit = owner
        .install_get_map_elements_selection(
            &domain.lease,
            1,
            [map].into_iter(),
            selected,
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    assert_eq!(commit.exported_roots.len(), 1);
    assert!(
        commit
            .rewritten_existing_roots
            .as_ref()
            .is_some_and(|roots| roots.len() == 2)
    );
    assert_eq!(
        commit.exported_roots[0].decode().unwrap(),
        DecodedExecutionWord::Small(20)
    );
    assert_eq!(commit.report.exported_roots, 1);
    // A fitting selection can preserve its publication. Full collection must
    // replace it before the old selection can exercise stale-source refusal.
    let mut retained = commit
        .rewritten_existing_roots
        .expect("the selection commit retains its complete root inventory")
        .into_vec();
    retained.extend_from_slice(&commit.exported_roots);
    let before_collection = owner.root_scan_identity(&domain.lease).unwrap();
    owner
        .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Full, &mut retained)
        .unwrap();
    assert!(
        !before_collection.same_publication(&owner.root_scan_identity(&domain.lease).unwrap()),
        "the stale-selection control replaces the original publication"
    );
    let after = owner_projection_state(&owner);
    assert!(matches!(
        owner.try_install_resident_get_map_elements_selection(&domain.lease, stale),
        Err((
            _,
            RegionSetPersistentMapPairFailure {
                rejection: RegionSetPersistentMapPairRejection::InvalidSource,
                ..
            }
        ))
    ));
    assert_eq!(owner_projection_state(&owner), after);
    owner.close();

    // Build the Hybrid through the same stopped point-update and removal
    // transactions as production, preserving a base hit, an override and
    // a removed base key rather than fabricating overlay route hashes.
    let store = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domain.vm.clone(),
            (1..=3)
                .map(|key| (persistent_small(key), persistent_small(key * 10)))
                .collect(),
        )
        .unwrap(),
    );
    let mut hybrid = RegionSetOwner::build(&domain.lease, hamt_only_input(&store, 1, 1)).unwrap();
    let map = external_word(1);
    let key_word = ExecutionWord::small(1).unwrap();
    let value_word = ExecutionWord::small(99).unwrap();
    let hash = store
        .map_update_hash_for_test(&persistent_small(1))
        .unwrap();
    let receipt = hybrid
        .prepare_map_update_point_receipt(
            &domain.lease,
            71,
            1,
            map,
            2,
            key_word,
            3,
            value_word,
            hash,
            PreparedMapUpdatePointRoute::Base {
                candidate: 0,
                insertion: 0,
            },
        )
        .unwrap();
    let RegionSetMapUpdatePointCommit::Changed {
        rewritten_existing_roots: roots,
        result_root_ordinal,
        ..
    } = hybrid
        .install_prepared_map_update_point(
            &domain.lease,
            71,
            Box::new([map, map, key_word, value_word]),
            receipt,
        )
        .unwrap()
    else {
        panic!("a base override must publish a Hybrid");
    };
    let map = roots[result_root_ordinal];
    assert!(
        !hybrid
            .map_update_hamt_descriptor(map)
            .unwrap()
            .origins
            .is_empty()
    );
    let removed_key = ExecutionWord::small(3).unwrap();
    let hash = store
        .map_update_hash_for_test(&persistent_small(3))
        .unwrap();
    let receipt = hybrid
        .prepare_map_remove_point_receipt(
            &domain.lease,
            72,
            1,
            map,
            2,
            removed_key,
            hash,
            PreparedMapUpdatePointRoute::BaseRemove { candidate: 0 },
        )
        .unwrap();
    let RegionSetMapUpdatePointCommit::Changed {
        rewritten_existing_roots: roots,
        result_root_ordinal,
        ..
    } = hybrid
        .install_prepared_map_update_point(
            &domain.lease,
            72,
            Box::new([map, map, removed_key]),
            receipt,
        )
        .unwrap()
    else {
        panic!("the present base key must be removed");
    };
    let mut roots = [roots[result_root_ordinal]];
    for collect in [false, true] {
        for (key, expected) in [(1, Some(99)), (2, Some(20)), (3, None), (4, None)] {
            assert_eq!(
                routed_lookup(&mut hybrid, &domain, &mut roots[0], key, collect, None),
                expected
            );
        }
    }
    hybrid.close();

    // A compound overlay candidate cannot use the immediate-key shortcut.
    // Use the ordinary point producer and query the exact same tuple root,
    // forcing admission, duplicate canonicalization and retained-route GC.
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let (tuple_key, _probe) = fragments.tuple_root(&[77]);
    let hash = store.map_update_hash_for_test(&tuple_key).unwrap();
    let mut compound = RegionSetOwner::build(&domain.lease, hamt_only_input(&store, 1, 1)).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let element = builder.small(77)?;
        let tuple = builder.tuple(&[element])?;
        builder.select_result(tuple)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([])).unwrap(),
    )
    .unwrap();
    let built = compound
        .install_prepared_term_build(
            &domain.lease,
            Box::new([external_word(1)]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap();
    let map = built.rewritten_existing_roots.as_ref().unwrap()[0];
    let tuple = built.exported_root;
    let value = ExecutionWord::small(99).unwrap();
    let receipt = compound
        .prepare_map_update_point_receipt(
            &domain.lease,
            73,
            1,
            map,
            2,
            tuple,
            3,
            value,
            hash,
            PreparedMapUpdatePointRoute::Missing { insertion: 0 },
        )
        .unwrap();
    let RegionSetMapUpdatePointCommit::Changed {
        rewritten_existing_roots: roots,
        result_root_ordinal,
        ..
    } = compound
        .install_prepared_map_update_point(
            &domain.lease,
            73,
            Box::new([map, map, tuple, value]),
            receipt,
        )
        .unwrap()
    else {
        panic!("the compound missing key publishes a resident overlay");
    };
    let mut map = roots[result_root_ordinal];
    assert_eq!(
        routed_lookup(&mut compound, &domain, &mut map, 1, true, Some(roots[2])),
        Some(99)
    );
    compound.close();
}

#[test]
fn operand_local_arithmetic_order_is_bounded_and_keeps_map_keys_exact() {
    fn activate(
        domain: &Domain,
        literal: &EtfTerm,
        generation: u64,
    ) -> crate::ActivatedModuleLiteralCohort {
        domain
            .lease
            .activate_module_literal_image(
                &[ModuleLiteralInput::etf(literal)],
                crate::ModuleLiteralActivationIdentity::new(
                    NonZeroU64::new(1).unwrap(),
                    NonZeroU64::new(generation).unwrap(),
                ),
                |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
            )
            .unwrap()
    }

    fn finish(
        owner: &RegionSetOwner,
        resident: ExecutionWord,
        cohort: &crate::ActivatedModuleLiteralCohort,
    ) -> std::cmp::Ordering {
        let mut workspace = PreparedLexicalSemanticWorkspace::new();
        workspace.try_reserve_pair_capacity(8, 4).unwrap();
        loop {
            match resume_activated_equality(
                owner,
                &mut workspace,
                resident,
                cohort,
                PreparedLexicalSemanticPurpose::ArithmeticOrder,
                1,
            )
            .unwrap()
            {
                PreparedLexicalSemanticWorkspaceProgress::Pending { work_charged } => {
                    assert_eq!(work_charged, 1);
                }
                PreparedLexicalSemanticWorkspaceProgress::NeedCapacity { work_charged, .. } => {
                    assert!(work_charged <= 1);
                    workspace.try_reserve_pending_pair_capacity().unwrap();
                }
                PreparedLexicalSemanticWorkspaceProgress::Ready {
                    result: PreparedLexicalSemanticResult::Ordering(order),
                    ..
                } => return order,
                PreparedLexicalSemanticWorkspaceProgress::Ready { result, .. } => {
                    panic!("arithmetic ordering returned {result:?}")
                }
            }
        }
    }

    let domain = Domain::new();
    let empty = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let one_float = activate(
        &domain,
        &EtfTerm::Float(erly_etf::EtfFloat::try_from(1.0).unwrap()),
        1,
    );
    let one_and_half = activate(
        &domain,
        &EtfTerm::Float(erly_etf::EtfFloat::try_from(1.5).unwrap()),
        2,
    );
    assert_eq!(
        finish(&empty, ExecutionWord::small(1).unwrap(), &one_float),
        std::cmp::Ordering::Equal
    );
    assert_eq!(
        finish(&empty, ExecutionWord::small(2).unwrap(), &one_and_half),
        std::cmp::Ordering::Greater
    );
    let two_pow_53 = activate(
        &domain,
        &EtfTerm::Float(erly_etf::EtfFloat::try_from(9_007_199_254_740_992.0).unwrap()),
        8,
    );
    assert_eq!(
        finish(
            &empty,
            ExecutionWord::small(9_007_199_254_740_993).unwrap(),
            &two_pow_53,
        ),
        std::cmp::Ordering::Greater
    );
    let negative_one_and_half = activate(
        &domain,
        &EtfTerm::Float(erly_etf::EtfFloat::try_from(-1.5).unwrap()),
        7,
    );
    assert_eq!(
        finish(
            &empty,
            ExecutionWord::small(-1).unwrap(),
            &negative_one_and_half,
        ),
        std::cmp::Ordering::Greater
    );
    assert_eq!(
        finish(
            &empty,
            ExecutionWord::small(-2).unwrap(),
            &negative_one_and_half,
        ),
        std::cmp::Ordering::Less
    );
    empty.close();

    let resident_big = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![Some(big_int(ResidentBigIntSign::Positive, &[128, 1]))]
                .into_boxed_slice(),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 1,
        },
    )
    .unwrap();
    let resident_big_word = ExecutionWord::external(ExternalKind::Boxed, 1, 0).unwrap();
    let two_pow_64 = activate(
        &domain,
        &EtfTerm::Float(erly_etf::EtfFloat::try_from(18_446_744_073_709_551_616.0).unwrap()),
        3,
    );
    assert_eq!(
        finish(&resident_big, resident_big_word, &two_pow_64),
        std::cmp::Ordering::Greater
    );
    resident_big.close();

    let resident_float = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![Some(float(18_446_744_073_709_551_616.0))]
                .into_boxed_slice(),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 1,
        },
    )
    .unwrap();
    let bigger_integer = activate(
        &domain,
        &EtfTerm::BigInt(erly_etf::BigInt {
            sign: erly_etf::Sign::Positive,
            digits: vec![128, 0, 0, 0, 0, 0, 0, 0, 1],
        }),
        4,
    );
    assert_eq!(
        finish(&resident_float, resident_big_word, &bigger_integer),
        std::cmp::Ordering::Less
    );
    resident_float.close();

    let resident_map = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![Some(ResidentDescriptorInput::FlatMap(
                ResidentFlatMapDescriptor::new(
                    1,
                    FlatMapPhysicalOrder::CanonicalAtBuild,
                    vec![
                        ExecutionWord::small(1).unwrap(),
                        ExecutionWord::small(1).unwrap(),
                    ]
                    .into_boxed_slice(),
                )
                .unwrap(),
            ))]
            .into_boxed_slice(),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 1,
        },
    )
    .unwrap();
    let resident_map_word = ExecutionWord::external(ExternalKind::Boxed, 1, 0).unwrap();
    let equal_value = activate(
        &domain,
        &EtfTerm::Map(vec![(
            EtfTerm::SmallInteger(1),
            EtfTerm::Float(erly_etf::EtfFloat::try_from(1.0).unwrap()),
        )]),
        5,
    );
    let unlike_key = activate(
        &domain,
        &EtfTerm::Map(vec![(
            EtfTerm::Float(erly_etf::EtfFloat::try_from(1.0).unwrap()),
            EtfTerm::SmallInteger(1),
        )]),
        6,
    );
    assert_eq!(
        finish(&resident_map, resident_map_word, &equal_value),
        std::cmp::Ordering::Equal
    );
    assert_eq!(
        finish(&resident_map, resident_map_word, &unlike_key),
        std::cmp::Ordering::Less
    );
    resident_map.close();
}

#[test]
fn resident_flat_map_comparison_respects_canonical_atom_name_order_over_registry_order() {
    let domain = Domain::new();
    let b_name = Atom::from_utf8(b"bb_f0001_resident_atom").unwrap();
    let a_name = Atom::from_utf8(b"aa_f0001_resident_atom").unwrap();
    let b_atom = atom_registry::intern_atom(&b_name);
    let a_atom = atom_registry::intern_atom(&a_name);
    assert!(b_atom.index() < a_atom.index());
    assert!(b_atom.atom().as_str() > a_atom.atom().as_str());

    let b_word = ExecutionWord::atom(b_atom.index()).unwrap();
    let a_word = ExecutionWord::atom(a_atom.index()).unwrap();

    // Resident flat maps F1 = #{b => 10, a => 20} and F2 = #{b => 5, a => 30}
    // In physical order (LoaderMapKeyOrder), b comes before a because b.index() < a.index().
    let f1_desc = ResidentFlatMapDescriptor::new(
        2,
        FlatMapPhysicalOrder::CanonicalAtBuild,
        vec![
            b_word,
            ExecutionWord::small(10).unwrap(),
            a_word,
            ExecutionWord::small(20).unwrap(),
        ]
        .into_boxed_slice(),
    )
    .unwrap();

    let f2_desc = ResidentFlatMapDescriptor::new(
        2,
        FlatMapPhysicalOrder::CanonicalAtBuild,
        vec![
            b_word,
            ExecutionWord::small(5).unwrap(),
            a_word,
            ExecutionWord::small(30).unwrap(),
        ]
        .into_boxed_slice(),
    )
    .unwrap();

    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(ResidentDescriptorInput::FlatMap(f1_desc)),
                Some(ResidentDescriptorInput::FlatMap(f2_desc)),
            ]
            .into_boxed_slice(),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 2,
        },
    )
    .unwrap();

    let f1_word = ExecutionWord::external(ExternalKind::Boxed, 1, 0).unwrap();
    let f2_word = ExecutionWord::external(ExternalKind::Boxed, 2, 0).unwrap();

    // Activated cohort for empty semantic capability
    let cohort = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&EtfTerm::Nil)],
            crate::ModuleLiteralActivationIdentity::new(
                NonZeroU64::new(1).unwrap(),
                NonZeroU64::new(10).unwrap(),
            ),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let capability = cohort.lexical_semantic_capability();

    let compare_resident =
        |left: ExecutionWord, right: ExecutionWord, purpose: PreparedLexicalSemanticPurpose| {
            let mut workspace = PreparedLexicalSemanticWorkspace::new();
            workspace.try_reserve_pair_capacity(16, 8).unwrap();
            loop {
                match owner
                    .start_or_resume_lexical_semantic_pair(
                        &mut workspace,
                        &capability,
                        purpose,
                        PreparedLexicalSemanticOperandRef::Resident(left),
                        PreparedLexicalSemanticOperandRef::Resident(right),
                        1,
                    )
                    .unwrap()
                {
                    PreparedLexicalSemanticWorkspaceProgress::Pending { .. } => {}
                    PreparedLexicalSemanticWorkspaceProgress::NeedCapacity { .. } => {
                        workspace.try_reserve_pending_pair_capacity().unwrap();
                    }
                    PreparedLexicalSemanticWorkspaceProgress::Ready {
                        result: PreparedLexicalSemanticResult::Ordering(order),
                        ..
                    } => return order,
                    PreparedLexicalSemanticWorkspaceProgress::Ready { result, .. } => {
                        panic!("unexpected result: {result:?}");
                    }
                }
            }
        };

    // Under canonical exact atom name order:
    // canonical key 0 is "aa..." (value 20 in F1, 30 in F2 -> 20 < 30 -> Less).
    // Under the old bug (physical order), key 0 was "bb..." (10 vs 5 -> Greater).
    assert_eq!(
        compare_resident(f1_word, f2_word, PreparedLexicalSemanticPurpose::TotalOrder),
        std::cmp::Ordering::Less,
        "F1 < F2 under TotalOrder"
    );
    assert_eq!(
        compare_resident(
            f1_word,
            f2_word,
            PreparedLexicalSemanticPurpose::ArithmeticOrder
        ),
        std::cmp::Ordering::Less,
        "F1 < F2 under ArithmeticOrder"
    );
    assert_eq!(
        compare_resident(f2_word, f1_word, PreparedLexicalSemanticPurpose::TotalOrder),
        std::cmp::Ordering::Greater,
        "F2 > F1 under TotalOrder"
    );

    // Differing atom keys: intern b, c, d, a in that order
    let c_name = Atom::from_utf8(b"cc_f0001_resident_atom").unwrap();
    let d_name = Atom::from_utf8(b"dd_f0001_resident_atom").unwrap();
    let c_atom = atom_registry::intern_atom(&c_name);
    let d_atom = atom_registry::intern_atom(&d_name);
    let c_word = ExecutionWord::atom(c_atom.index()).unwrap();
    let d_word = ExecutionWord::atom(d_atom.index()).unwrap();

    // F3 = #{b => 1, d => 1}, F4 = #{c => 1, a => 1}
    // Physical pairs: F3 has [b, d], F4 has [c, a].
    // Canonical keys: F3 has [b, d], F4 has [a, c].
    // Smallest key is 'a' which is unique to F4 -> F4 < F3 (F3 > F4).
    let f3_desc = ResidentFlatMapDescriptor::new(
        2,
        FlatMapPhysicalOrder::CanonicalAtBuild,
        vec![
            b_word,
            ExecutionWord::small(1).unwrap(),
            d_word,
            ExecutionWord::small(1).unwrap(),
        ]
        .into_boxed_slice(),
    )
    .unwrap();

    let f4_desc = ResidentFlatMapDescriptor::new(
        2,
        FlatMapPhysicalOrder::CanonicalAtBuild,
        vec![
            c_word,
            ExecutionWord::small(1).unwrap(),
            a_word,
            ExecutionWord::small(1).unwrap(),
        ]
        .into_boxed_slice(),
    )
    .unwrap();

    let owner2 = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(ResidentDescriptorInput::FlatMap(f3_desc)),
                Some(ResidentDescriptorInput::FlatMap(f4_desc)),
            ]
            .into_boxed_slice(),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 2,
        },
    )
    .unwrap();
    let f3_word = ExecutionWord::external(ExternalKind::Boxed, 1, 0).unwrap();
    let f4_word = ExecutionWord::external(ExternalKind::Boxed, 2, 0).unwrap();

    let compare_owner2 =
        |left: ExecutionWord, right: ExecutionWord, purpose: PreparedLexicalSemanticPurpose| {
            let mut workspace = PreparedLexicalSemanticWorkspace::new();
            workspace.try_reserve_pair_capacity(16, 8).unwrap();
            loop {
                match owner2
                    .start_or_resume_lexical_semantic_pair(
                        &mut workspace,
                        &capability,
                        purpose,
                        PreparedLexicalSemanticOperandRef::Resident(left),
                        PreparedLexicalSemanticOperandRef::Resident(right),
                        1,
                    )
                    .unwrap()
                {
                    PreparedLexicalSemanticWorkspaceProgress::Pending { .. } => {}
                    PreparedLexicalSemanticWorkspaceProgress::NeedCapacity { .. } => {
                        workspace.try_reserve_pending_pair_capacity().unwrap();
                    }
                    PreparedLexicalSemanticWorkspaceProgress::Ready {
                        result: PreparedLexicalSemanticResult::Ordering(order),
                        ..
                    } => return order,
                    PreparedLexicalSemanticWorkspaceProgress::Ready { result, .. } => {
                        panic!("unexpected result: {result:?}");
                    }
                }
            }
        };

    assert_eq!(
        compare_owner2(f3_word, f4_word, PreparedLexicalSemanticPurpose::TotalOrder),
        std::cmp::Ordering::Greater,
        "F3 > F4 under TotalOrder"
    );

    // ExactEquality and TotalOrder against Activated Module Literal Fragment
    // Literal F1 = #{b => 10, a => 20}
    let f1_literal = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&EtfTerm::Map(vec![
                (EtfTerm::Atom(b_name), EtfTerm::SmallInteger(10)),
                (EtfTerm::Atom(a_name), EtfTerm::SmallInteger(20)),
            ]))],
            crate::ModuleLiteralActivationIdentity::new(
                NonZeroU64::new(1).unwrap(),
                NonZeroU64::new(20).unwrap(),
            ),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();

    let mut workspace = PreparedLexicalSemanticWorkspace::new();
    workspace.try_reserve_pair_capacity(16, 8).unwrap();
    let is_exact = loop {
        match resume_activated_equality(
            &owner,
            &mut workspace,
            f1_word,
            &f1_literal,
            PreparedLexicalSemanticPurpose::ExactEquality,
            1,
        )
        .unwrap()
        {
            PreparedLexicalSemanticWorkspaceProgress::Pending { .. } => {}
            PreparedLexicalSemanticWorkspaceProgress::NeedCapacity { .. } => {
                workspace.try_reserve_pending_pair_capacity().unwrap();
            }
            PreparedLexicalSemanticWorkspaceProgress::Ready {
                result: PreparedLexicalSemanticResult::Equality(equal),
                ..
            } => break equal,
            PreparedLexicalSemanticWorkspaceProgress::Ready { result, .. } => {
                panic!("unexpected result: {result:?}");
            }
        }
    };
    assert!(
        is_exact,
        "F1 resident flat map matches activated literal under ExactEquality"
    );

    let is_order = loop {
        match resume_activated_equality(
            &owner,
            &mut workspace,
            f1_word,
            &f1_literal,
            PreparedLexicalSemanticPurpose::TotalOrder,
            1,
        )
        .unwrap()
        {
            PreparedLexicalSemanticWorkspaceProgress::Pending { .. } => {}
            PreparedLexicalSemanticWorkspaceProgress::NeedCapacity { .. } => {
                workspace.try_reserve_pending_pair_capacity().unwrap();
            }
            PreparedLexicalSemanticWorkspaceProgress::Ready {
                result: PreparedLexicalSemanticResult::Ordering(order),
                ..
            } => break order,
            PreparedLexicalSemanticWorkspaceProgress::Ready { result, .. } => {
                panic!("unexpected result: {result:?}");
            }
        }
    };
    assert_eq!(
        is_order,
        std::cmp::Ordering::Equal,
        "F1 matches activated literal under TotalOrder"
    );

    owner.close();
    owner2.close();
}

#[test]
fn flat_map_point_update_and_remove_materializes_canonical_direct_flat() {
    let domain = Domain::new();
    let b_name = Atom::from_utf8(b"bb_f0001_point_atom").unwrap();
    let a_name = Atom::from_utf8(b"aa_f0001_point_atom").unwrap();
    let b_atom = atom_registry::intern_atom(&b_name);
    let a_atom = atom_registry::intern_atom(&a_name);
    assert!(b_atom.index() < a_atom.index());
    assert!(b_atom.atom().as_str() > a_atom.atom().as_str());

    let b_word = ExecutionWord::atom(b_atom.index()).unwrap();
    let a_word = ExecutionWord::atom(a_atom.index()).unwrap();

    // Map: physical slots: [b, 10, a, 20]
    // Canonical order: canonical pair 0 is 'a', canonical pair 1 is 'b'.
    let descriptor = ResidentFlatMapDescriptor::new(
        2,
        FlatMapPhysicalOrder::CanonicalAtBuild,
        vec![
            b_word,
            ExecutionWord::small(10).unwrap(),
            a_word,
            ExecutionWord::small(20).unwrap(),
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

    let grown = owner
        .grow_stopped_inner(
            Some(&domain.lease),
            Box::new([external_word(1)]),
            B5Growth {
                young_capacity: 0,
                old_capacity: 0,
                cold_capacity: 8,
            },
            RelocationFaultSelector::default(),
        )
        .ok()
        .expect("grow");
    owner = grown.owner;
    let source = grown.roots[0];

    let direct_pairs = |owner: &RegionSetOwner, map_word: ExecutionWord| {
        let DecodedExecutionWord::Direct(reference) = map_word.decode().unwrap() else {
            panic!("a point update publishes a direct FlatMap head");
        };
        let live = LiveB5Source::open(owner).unwrap();
        let (space, start, _) = live
            .direct_coordinate(reference, RelocationWordLocation::Root(0))
            .unwrap();
        let view = DirectMapAllocationView::at(&live, space, start)
            .unwrap()
            .unwrap();
        let DirectMapAllocationKind::FlatMap { pair_count } = view.kind() else {
            panic!("a Flat point update must preserve the Flat representation");
        };
        let tuple_word = live
            .word(space, start + 2)
            .unwrap()
            .decode_execution()
            .unwrap();
        assert_eq!(
            LiveRegionSemanticSource::direct_flat_map_keys_tuple_arity(&live, tuple_word).unwrap(),
            pair_count
        );
        let DecodedExecutionWord::Direct(tuple_reference) = tuple_word.decode().unwrap() else {
            panic!("a nonempty FlatMap carries its separate keys Tuple");
        };
        let (tuple_space, tuple_start, _) = live
            .direct_coordinate(tuple_reference, RelocationWordLocation::Root(0))
            .unwrap();
        let mut pairs = Vec::with_capacity(pair_count);
        for pair in 0..pair_count {
            let key = live
                .word(tuple_space, tuple_start + 1 + pair)
                .unwrap()
                .decode_execution()
                .unwrap();
            let value = live
                .word(space, start + 3 + pair)
                .unwrap()
                .decode_execution()
                .unwrap();
            pairs.push((key, value));
        }
        pairs
    };

    let cohort = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&EtfTerm::Nil)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let capability = cohort.lexical_semantic_capability();

    let lookup = |owner: &RegionSetOwner,
                  map_word: ExecutionWord,
                  key_word: ExecutionWord,
                  purpose: PreparedLexicalSemanticPurpose|
     -> (Option<usize>, Option<ExecutionWord>) {
        let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
        workspace.semantic.try_reserve_pair_capacity(2, 0).unwrap();
        let mut semantic_roots = Vec::new();
        let roots = [map_word, key_word];
        let selected_pair;
        loop {
            let progress = owner
                .start_or_resume_map_update_semantic_pair(
                    &domain.lease,
                    100,
                    &mut workspace,
                    PreparedMapUpdateResidentRootSet::new(&roots, &semantic_roots),
                    &capability,
                    purpose,
                    PreparedLexicalSemanticOperandRef::Resident(roots[0]),
                    Some(0),
                    None,
                    PreparedLexicalSemanticOperandRef::Resident(roots[1]),
                    Some(1),
                    None,
                    64,
                )
                .unwrap();
            match progress {
                PreparedMapUpdateCandidateSemanticProgress::Pending { .. } => {}
                PreparedMapUpdateCandidateSemanticProgress::NeedPairCapacity { .. } => {
                    workspace.try_reserve_pending_pair_capacity().unwrap();
                }
                PreparedMapUpdateCandidateSemanticProgress::NeedResidentIdentityCapacity {
                    ..
                } => {
                    workspace
                        .try_reserve_pending_resident_identity_capacity()
                        .unwrap();
                }
                PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRoot {
                    need,
                    ..
                } => {
                    let source = PreparedMapUpdateResidentRootSet::new(&roots, &semantic_roots)
                        .word(need.source_role())
                        .unwrap();
                    let mut child = ExecutionWord::nil();
                    owner
                        .fulfill_map_update_resident_semantic_root(
                            &domain.lease,
                            source,
                            100,
                            need.source_role(),
                            &need,
                            &mut child,
                        )
                        .unwrap();
                    let role = roots.len() + semantic_roots.len();
                    semantic_roots.push(child);
                    workspace.bind_resident_semantic_root(&need, role).unwrap();
                }
                PreparedMapUpdateCandidateSemanticProgress::RetireDuplicateResidentRoot {
                    duplicate_role,
                    ..
                } => {
                    assert_eq!(duplicate_role + 1, roots.len() + semantic_roots.len());
                    semantic_roots.pop();
                }
                PreparedMapUpdateCandidateSemanticProgress::ReadyMembership {
                    selected, ..
                } => {
                    selected_pair = selected;
                    break;
                }
                other => panic!("unexpected progress: {other:?}"),
            }
        }

        let value_word = if purpose == PreparedLexicalSemanticPurpose::GetMapElements
            && selected_pair.is_some()
        {
            let selection = owner
                .finish_map_update_get_map_elements_selection(
                    &domain.lease,
                    100,
                    &mut workspace,
                    PreparedMapUpdateResidentRootSet::new(&roots, &semantic_roots),
                    &capability,
                    PreparedLexicalSemanticOperandRef::Resident(roots[0]),
                    Some(0),
                    None,
                )
                .unwrap();
            let words = match owner
                .try_install_resident_get_map_elements_selection(&domain.lease, selection)
            {
                Ok(Ok(words)) => words,
                _ => panic!("expected installed get_map_elements words"),
            };
            Some(words[0])
        } else {
            None
        };

        (selected_pair, value_word)
    };

    // Verify canonical lookups on the initial map #{b => 10, a => 20}:
    // In canonical order, 'a' comes before 'b', so 'a' has canonical pair 0 and 'b' has canonical pair 1.
    let (a_membership_pair, _) = lookup(
        &owner,
        source,
        a_word,
        PreparedLexicalSemanticPurpose::MapMembership,
    );
    assert_eq!(a_membership_pair, Some(0), "canonical pair for 'a' is 0");
    let (a_get_pair, a_val) = lookup(
        &owner,
        source,
        a_word,
        PreparedLexicalSemanticPurpose::GetMapElements,
    );
    assert_eq!(a_get_pair, Some(0));
    assert_eq!(a_val, Some(ExecutionWord::small(20).unwrap()));

    let (b_membership_pair, _) = lookup(
        &owner,
        source,
        b_word,
        PreparedLexicalSemanticPurpose::MapMembership,
    );
    assert_eq!(b_membership_pair, Some(1), "canonical pair for 'b' is 1");
    let (b_get_pair, b_val) = lookup(
        &owner,
        source,
        b_word,
        PreparedLexicalSemanticPurpose::GetMapElements,
    );
    assert_eq!(b_get_pair, Some(1));
    assert_eq!(b_val, Some(ExecutionWord::small(10).unwrap()));

    // Replace canonical pair 0 ('a', which is physical pair 1) with value 99
    let a_pair = a_membership_pair.unwrap();
    let new_val = ExecutionWord::small(99).unwrap();
    let replace_receipt = owner
        .prepare_map_update_point_receipt(
            &domain.lease,
            120,
            1,
            source,
            2,
            a_word,
            3,
            new_val,
            0,
            PreparedMapUpdatePointRoute::FlatReplace {
                pair: a_pair,
                pair_count: 2,
            },
        )
        .unwrap();

    let replace_commit = owner
        .install_prepared_map_update_point(
            &domain.lease,
            120,
            vec![source, source, a_word, new_val].into_boxed_slice(),
            replace_receipt,
        )
        .unwrap();

    let RegionSetMapUpdatePointCommit::Changed {
        rewritten_existing_roots: roots_after_replace,
        ..
    } = replace_commit
    else {
        panic!("expected Changed commit");
    };
    let updated_map_word = roots_after_replace[1];

    // Verify through semantic lookup that:
    // 'a' has value 99
    // 'b' retains value 10
    let (_, a_updated_val) = lookup(
        &owner,
        updated_map_word,
        a_word,
        PreparedLexicalSemanticPurpose::GetMapElements,
    );
    assert_eq!(a_updated_val, Some(new_val));
    let (_, b_val_after_replace) = lookup(
        &owner,
        updated_map_word,
        b_word,
        PreparedLexicalSemanticPurpose::GetMapElements,
    );
    assert_eq!(b_val_after_replace, Some(ExecutionWord::small(10).unwrap()));

    assert_eq!(
        direct_pairs(&owner, updated_map_word),
        vec![
            (b_word, ExecutionWord::small(10).unwrap()),
            (a_word, new_val),
        ]
    );

    // Now remove canonical pair 0 ('a', which is physical pair 1)
    let remove_receipt = owner
        .prepare_map_update_point_receipt(
            &domain.lease,
            121,
            1,
            updated_map_word,
            2,
            a_word,
            3,
            ExecutionWord::nil(),
            0,
            PreparedMapUpdatePointRoute::FlatRemove {
                pair: a_pair,
                pair_count: 2,
            },
        )
        .unwrap();

    let remove_commit = owner
        .install_prepared_map_update_point(
            &domain.lease,
            121,
            vec![
                updated_map_word,
                updated_map_word,
                a_word,
                ExecutionWord::nil(),
            ]
            .into_boxed_slice(),
            remove_receipt,
        )
        .unwrap();

    let RegionSetMapUpdatePointCommit::Changed {
        rewritten_existing_roots: roots_after_remove,
        ..
    } = remove_commit
    else {
        panic!("expected Changed commit");
    };
    let removed_map_word = roots_after_remove[1];

    // Verify semantic lookup on removed map:
    // 'a' is no longer present
    // 'b' remains present with value 10 at pair 0
    let (a_removed_pair, _) = lookup(
        &owner,
        removed_map_word,
        a_word,
        PreparedLexicalSemanticPurpose::MapMembership,
    );
    assert_eq!(a_removed_pair, None);

    let (b_remaining_pair, b_remaining_val) = lookup(
        &owner,
        removed_map_word,
        b_word,
        PreparedLexicalSemanticPurpose::GetMapElements,
    );
    assert_eq!(b_remaining_pair, Some(0));
    assert_eq!(b_remaining_val, Some(ExecutionWord::small(10).unwrap()));

    assert_eq!(
        direct_pairs(&owner, removed_map_word),
        vec![(b_word, ExecutionWord::small(10).unwrap())]
    );

    owner.close();
}

#[test]
fn flat_replacement_detaches_with_qualified_literal_keys_tuple() {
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
    let area = cohort.resident_literal_area().unwrap().clone();
    area.enable_admission().unwrap();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let imported = owner
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([]),
            prepare_module_literal_batch(&cohort, &[0], &domain.lease),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let source = imported.exported_roots[0];
    let key = ExecutionWord::small(1).unwrap();
    let replacement = ExecutionWord::small(99).unwrap();
    let receipt = owner
        .prepare_map_update_point_receipt(
            &domain.lease,
            120,
            1,
            source,
            2,
            key,
            3,
            replacement,
            0,
            PreparedMapUpdatePointRoute::FlatReplace {
                pair: 0,
                pair_count: 2,
            },
        )
        .unwrap();
    let RegionSetMapUpdatePointCommit::Changed {
        rewritten_existing_roots,
        result_root_ordinal,
        ..
    } = owner
        .install_prepared_map_update_point(
            &domain.lease,
            120,
            Box::new([source, source, key, replacement]),
            receipt,
        )
        .unwrap()
    else {
        panic!("the present key must publish a Flat replacement");
    };
    let result = rewritten_existing_roots[result_root_ordinal];
    let live = LiveB5Source::open(&owner).unwrap();
    let DecodedExecutionWord::Direct(reference) = result.decode().unwrap() else {
        panic!("the replacement must own a direct FlatMap head");
    };
    let (space, start, _) = live
        .direct_coordinate(reference, RelocationWordLocation::Root(0))
        .unwrap();
    let view = DirectMapAllocationView::at(&live, space, start)
        .unwrap()
        .unwrap();
    assert_eq!(
        view.kind(),
        DirectMapAllocationKind::FlatMap { pair_count: 2 }
    );
    let keys_tuple = live
        .word(space, start + 2)
        .unwrap()
        .decode_execution()
        .unwrap();
    let DecodedExecutionWord::External(keys_reference) = keys_tuple.decode().unwrap() else {
        panic!("the replacement reuses its admitted literal keys tuple");
    };
    let (_, keys_area) = live
        .literal_area_binding(keys_reference, RelocationWordLocation::Root(0))
        .unwrap();
    assert!(keys_area.same_source(&area));

    for copy_literals in [false, true] {
        let detached = if copy_literals {
            let mut session = owner
                .start_persistent_term_root_batch_detach(&domain.lease, vec![result])
                .unwrap();
            finish_fragment_detach_session_for_test(&mut owner, &domain.lease, &mut session);
            owner
                .finish_fragment_root_batch_detach(&domain.lease, session)
                .unwrap()
        } else {
            owner
                .detach_fragment_root_batch(&domain.lease, &[result])
                .unwrap()
        };
        let mut receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let installed = receiver
            .install_fragment_root_batch(
                &domain.lease,
                Box::new([]),
                detached.fragment,
                1,
                RegionSetFragmentInstallVHeapBase::default(),
            )
            .unwrap();
        assert_eq!(
            resident_map_pairs(&receiver, installed.exported_roots[0]),
            vec![
                (key, replacement),
                (
                    ExecutionWord::small(2).unwrap(),
                    ExecutionWord::small(20).unwrap(),
                ),
            ],
        );
        receiver.close();
    }
    drop(imported.literal_area_admissions);
    owner.close();
}

#[test]
fn flat_area_point_updates_translate_canonical_pair_ordinals() {
    fn keys_tuple(owner: &RegionSetOwner, map: ExecutionWord) -> ExecutionWord {
        let source = LiveB5Source::open(owner).unwrap();
        match map.decode().unwrap() {
            DecodedExecutionWord::Direct(reference) => {
                let (space, start, _) = source
                    .direct_coordinate(reference, RelocationWordLocation::Root(0))
                    .unwrap();
                source
                    .word(space, start + 2)
                    .unwrap()
                    .decode_execution()
                    .unwrap()
            }
            DecodedExecutionWord::External(reference) => {
                let location = RelocationWordLocation::Root(0);
                let kind =
                    LiteralAreaMapAllocationView::public_value_kind(&source, reference, location)
                        .unwrap()
                        .expect("the source remains a public literal FlatMap");
                let view =
                    LiteralAreaMapAllocationView::at(&source, reference, kind, location).unwrap();
                match view.field_at(2, location).unwrap().unwrap() {
                    LiteralAreaMapAllocationField::PublicValue { value } => value,
                    _ => panic!("the FlatMap's key tuple is a public value"),
                }
            }
            _ => panic!("the FlatMap head is boxed"),
        }
    }

    let domain = Domain::new();
    let later_name = Atom::from_utf8(b"zz_flat_point_area_atom").unwrap();
    let earlier_name = Atom::from_utf8(b"aa_flat_point_area_atom").unwrap();
    let later = atom_registry::intern_atom(&later_name);
    let earlier = atom_registry::intern_atom(&earlier_name);
    assert!(later.index() < earlier.index());
    assert!(later.atom().as_str() > earlier.atom().as_str());
    let later_word = ExecutionWord::atom(later.index()).unwrap();
    let earlier_word = ExecutionWord::atom(earlier.index()).unwrap();
    let literal = EtfTerm::Map(vec![
        (EtfTerm::Atom(later_name), EtfTerm::SmallInteger(20)),
        (EtfTerm::Atom(earlier_name), EtfTerm::SmallInteger(10)),
    ]);
    let cohort = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&literal)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let area = cohort.resident_literal_area().unwrap().clone();
    area.enable_admission().unwrap();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let imported = owner
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([]),
            prepare_module_literal_batch(&cohort, &[0], &domain.lease),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let source = imported.exported_roots[0];
    let original_keys_tuple = keys_tuple(&owner, source);
    let live = LiveB5Source::open(&owner).unwrap();
    let DecodedExecutionWord::External(map_reference) = source.decode().unwrap() else {
        panic!("the source map remains in its admitted literal area");
    };
    let location = RelocationWordLocation::Root(0);
    let kind = LiteralAreaMapAllocationView::public_value_kind(&live, map_reference, location)
        .unwrap()
        .unwrap();
    let map = LiteralAreaMapAllocationView::at(&live, map_reference, kind, location).unwrap();
    let tuple_word = match map.field_at(2, location).unwrap().unwrap() {
        LiteralAreaMapAllocationField::PublicValue { value } => value,
        _ => panic!("the FlatMap key tuple is public"),
    };
    assert_eq!(tuple_word, original_keys_tuple);
    let DecodedExecutionWord::External(tuple_reference) = tuple_word.decode().unwrap() else {
        panic!("the literal keys tuple retains its area coordinate");
    };
    let tuple = LiteralAreaObjectView::at(&live, tuple_reference, location).unwrap();
    assert_eq!(
        tuple.public_value_at(1, location).unwrap(),
        Some(later_word),
        "the physical tuple starts with the later atom"
    );
    assert_eq!(
        tuple.public_value_at(2, location).unwrap(),
        Some(earlier_word),
        "the physical tuple ends with the earlier atom"
    );
    assert_eq!(
        resident_map_pairs(&owner, source),
        vec![
            (earlier_word, ExecutionWord::small(10).unwrap()),
            (later_word, ExecutionWord::small(20).unwrap()),
        ]
    );

    let update = |owner: &mut RegionSetOwner, generation, map, key, value, route| {
        let receipt = owner
            .prepare_map_update_point_receipt(
                &domain.lease,
                generation,
                1,
                map,
                2,
                key,
                3,
                value,
                0,
                route,
            )
            .unwrap();
        match owner
            .install_prepared_map_update_point(
                &domain.lease,
                generation,
                Box::new([map, map, key, value]),
                receipt,
            )
            .unwrap()
        {
            RegionSetMapUpdatePointCommit::NoOp {
                rewritten_existing_roots,
                result_root_ordinal,
            }
            | RegionSetMapUpdatePointCommit::Changed {
                rewritten_existing_roots,
                result_root_ordinal,
                ..
            } => (
                rewritten_existing_roots[0],
                rewritten_existing_roots[result_root_ordinal],
            ),
        }
    };

    let (source, unchanged) = update(
        &mut owner,
        130,
        source,
        earlier_word,
        ExecutionWord::small(10).unwrap(),
        PreparedMapUpdatePointRoute::FlatReplace {
            pair: 0,
            pair_count: 2,
        },
    );
    assert_eq!(unchanged, source, "the canonical first pair is a no-op");
    let replacement = ExecutionWord::small(99).unwrap();
    let (_, area_updated) = update(
        &mut owner,
        131,
        source,
        earlier_word,
        replacement,
        PreparedMapUpdatePointRoute::FlatReplace {
            pair: 0,
            pair_count: 2,
        },
    );
    assert_eq!(keys_tuple(&owner, area_updated), original_keys_tuple);
    assert_eq!(
        resident_map_pairs(&owner, area_updated),
        vec![
            (later_word, ExecutionWord::small(20).unwrap()),
            (earlier_word, replacement),
        ]
    );

    let later_replacement = ExecutionWord::small(21).unwrap();
    let (_, direct_updated) = update(
        &mut owner,
        132,
        area_updated,
        later_word,
        later_replacement,
        PreparedMapUpdatePointRoute::FlatReplace {
            pair: 1,
            pair_count: 2,
        },
    );
    assert_eq!(keys_tuple(&owner, direct_updated), original_keys_tuple);
    assert_eq!(
        resident_map_pairs(&owner, direct_updated),
        vec![(later_word, later_replacement), (earlier_word, replacement)]
    );

    let (_, removed) = update(
        &mut owner,
        133,
        direct_updated,
        earlier_word,
        ExecutionWord::nil(),
        PreparedMapUpdatePointRoute::FlatRemove {
            pair: 0,
            pair_count: 2,
        },
    );
    assert_eq!(
        resident_map_pairs(&owner, removed),
        vec![(later_word, later_replacement)]
    );

    let middle_name = Atom::from_utf8(b"mm_flat_point_area_atom").unwrap();
    let middle = ExecutionWord::atom(atom_registry::intern_atom(&middle_name).index()).unwrap();
    let inserted_value = ExecutionWord::small(40).unwrap();
    let (_, inserted) = update(
        &mut owner,
        134,
        direct_updated,
        middle,
        inserted_value,
        PreparedMapUpdatePointRoute::FlatInsert {
            insertion: 2,
            pair_count: 2,
        },
    );
    assert_eq!(
        resident_map_pairs(&owner, inserted),
        vec![
            (later_word, later_replacement),
            (earlier_word, replacement),
            (middle, inserted_value),
        ]
    );
    let inserted_source = LiveB5Source::open(&owner).unwrap();
    let DecodedExecutionWord::Direct(tuple_reference) =
        keys_tuple(&owner, inserted).decode().unwrap()
    else {
        panic!("the direct insert creates a direct keys tuple");
    };
    let (space, tuple_start, _) = inserted_source
        .direct_coordinate(tuple_reference, RelocationWordLocation::Root(0))
        .unwrap();
    let physical_names = (0..3)
        .map(|offset| {
            let DecodedExecutionWord::Atom(index) = inserted_source
                .word(space, tuple_start + 1 + offset)
                .unwrap()
                .decode_execution()
                .unwrap()
                .decode()
                .unwrap()
            else {
                panic!("every inserted tuple slot remains an atom");
            };
            atom_registry::resolve(index).unwrap().name().to_owned()
        })
        .collect::<Vec<_>>();
    assert_eq!(
        physical_names,
        vec![
            "zz_flat_point_area_atom".to_owned(),
            "aa_flat_point_area_atom".to_owned(),
            "mm_flat_point_area_atom".to_owned(),
        ],
        "Flat insertion retains the source's physical loader order"
    );

    drop(imported.literal_area_admissions);
    owner.close();
}

fn point_validation_fragment(
    fragments: &HamtFragmentDomain,
    family: &str,
    bytes: &Arc<[u8]>,
    len: usize,
) -> SealedUniqueFragment {
    match family {
        "inline" => {
            assert!(len <= 64);
            let mut words = vec![0xa5a5_a5a5_a5a5_a5a5; len.div_ceil(8)];
            let padding = (8 - len % 8) % 8;
            if padding != 0 {
                *words.last_mut().unwrap() &= u64::MAX << (padding * 8);
            }
            fragments.sealed_inline_binary(ObjectKind::Binary, (len * 8) as u64, &words)
        }
        "leased" | "unaligned" => {
            assert!(len >= 65);
            let unaligned = family == "unaligned";
            fragments.sealed_leased_binary(
                BinaryStorage::ordinary(Arc::clone(bytes)),
                if unaligned {
                    ObjectKind::BitBinary
                } else {
                    ObjectKind::Binary
                },
                (len * 8) as u64 - if unaligned { 5 } else { 0 },
                if unaligned { 3 } else { 0 },
                1,
            )
        }
        "compound" => fragments.sealed_tuple(&[1, 2, 3]).0,
        _ => panic!("unsupported point-validation family {family}"),
    }
}

fn point_validation_value_score(
    value: &PersistentRoot,
    family: &str,
    bytes: &Arc<[u8]>,
    len: usize,
) -> u64 {
    use crate::execution_word::persistent_map::PersistentRootProjection;
    use crate::execution_word::persistent_map_store::{
        SemanticObjectHeader, SemanticScalar, SemanticValue, socket_persistent_header,
        socket_persistent_root_value,
    };
    use crate::execution_word::structural_fragment::FragmentBinaryProjection;
    match socket_persistent_root_value(value).unwrap() {
        SemanticValue::Scalar(SemanticScalar::Binary(binary)) => {
            let PersistentRootProjection::Fragment { backing, resolved } = value.project().unwrap()
            else {
                panic!("the point value retains its admitted Fragment");
            };
            match backing.binary_projection(resolved).unwrap() {
                FragmentBinaryProjection::Inline { bit_len, data, .. } => {
                    assert_eq!(family, "inline");
                    assert_eq!(bit_len, (len * 8) as u64);
                    for (index, word) in data.iter().enumerate() {
                        let width = (len - index * 8).min(8);
                        let expected =
                            u64::from_be_bytes([0xa5; 8]) & (u64::MAX << ((8 - width) * 8));
                        assert_eq!(word.scalar_payload_bits(), expected);
                    }
                }
                FragmentBinaryProjection::Leased {
                    bit_start,
                    bit_len,
                    kind,
                    ..
                }
                | FragmentBinaryProjection::Alias {
                    bit_start,
                    bit_len,
                    kind,
                    ..
                } => {
                    let unaligned = family == "unaligned";
                    assert_eq!(
                        kind,
                        if unaligned {
                            ObjectKind::BitBinary
                        } else {
                            ObjectKind::Binary
                        }
                    );
                    assert_eq!(bit_start, if unaligned { 3 } else { 0 });
                    assert_eq!(bit_len, (len * 8) as u64 - if unaligned { 5 } else { 0 });
                    // The exact immutable bytes and window establish content
                    // without reading the large payload a second time.
                    let (_, info, _) = value
                        .fragment_root()
                        .unwrap()
                        .joined_binary_observation(resolved)
                        .unwrap();
                    let info = info.expect("the leased value retains its original immutable bytes");
                    assert_eq!(info.id, bytes.as_ptr() as usize);
                    assert_eq!(info.size, bytes.len());
                }
            }
            binary.bit_len()
        }
        SemanticValue::Scalar(SemanticScalar::Small(value)) => value.value() as u64,
        SemanticValue::Object(object) => match socket_persistent_header(object).unwrap() {
            SemanticObjectHeader::Tuple { arity } => arity as u64,
            _ => panic!("the compound control must remain a tuple"),
        },
        _ => panic!("unexpected point-validation output family"),
    }
}

fn point_validation_resident_score(
    value: RegionSetTermRef<'_>,
    family: &str,
    bytes: &Arc<[u8]>,
    len: usize,
) -> u64 {
    match family {
        "small" => value.as_small().unwrap() as u64,
        "compound" => value.tuple_arity().unwrap().unwrap() as u64,
        _ => {
            let source = value.prepare_binary_match_source().unwrap().unwrap();
            let unaligned = family == "unaligned";
            assert_eq!(
                source.bit_len,
                (len * 8) as u64 - if unaligned { 5 } else { 0 }
            );
            assert_eq!(source.backing_bit_start(), if unaligned { 3 } else { 0 });
            if family == "inline" {
                assert_eq!(source.bytes(), &bytes[..len]);
            } else {
                assert!(std::ptr::eq(source.bytes(), bytes.as_ref()));
            }
            source.bit_len
        }
    }
}

fn point_validation_direct(
    domain: &Domain,
    fragments: &HamtFragmentDomain,
    family: &str,
    bytes: &Arc<[u8]>,
    len: usize,
) -> (RegionSetOwner, ExecutionWord) {
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let mut roots = Vec::new();
    let map_index = append_canonical_direct_map(
        &mut owner,
        domain,
        &mut roots,
        &(0..33).map(|key| (key, key)).collect::<Vec<_>>(),
    );
    let value = if family == "small" {
        ExecutionWord::small(7).unwrap()
    } else {
        let installed = owner
            .install_fragment_root_batch(
                &domain.lease,
                roots.clone().into_boxed_slice(),
                point_validation_fragment(fragments, family, bytes, len),
                1,
                RegionSetFragmentInstallVHeapBase::default(),
            )
            .unwrap();
        roots = installed.rewritten_existing_roots.into_vec();
        let value = installed.exported_roots[0];
        roots.push(value);
        value
    };
    let map = roots[map_index];
    let value_index = if family == "small" {
        roots.push(value);
        roots.len() - 1
    } else {
        roots.len() - 1
    };
    let key = ExecutionWord::small(1000).unwrap();
    let key_index = roots.len();
    roots.push(key);
    let hash = rooted_hash_for_detach_test(&owner, domain, key);
    let live = LiveB5Source::open_region_set_detach(&owner).unwrap();
    let DecodedExecutionWord::Direct(reference) = map.decode().unwrap() else {
        panic!("the builder publishes one direct Flat map");
    };
    let (space, start, _) = live
        .direct_coordinate(reference, RelocationWordLocation::Root(0))
        .unwrap();
    let view = DirectMapAllocationView::at(&live, space, start)
        .unwrap()
        .unwrap();
    let DirectMapAllocationKind::FlatMap { pair_count } = view.kind() else {
        panic!("the 33-pair builder map retains Flat physical order");
    };
    assert_eq!(pair_count, 33);
    let hashes = (0..pair_count)
        .map(|number| {
            rooted_hash_for_detach_test(
                &owner,
                domain,
                ExecutionWord::small(number as i64).unwrap(),
            )
        })
        .collect();
    let promotion =
        PreparedMapUpdateFlatPromotion::new(hashes, (0..=pair_count).collect(), pair_count)
            .unwrap();
    let receipt = owner
        .prepare_map_update_point_receipt(
            &domain.lease,
            900,
            map_index,
            map,
            key_index,
            key,
            value_index,
            value,
            hash,
            PreparedMapUpdatePointRoute::FlatPromote {
                insertion: pair_count,
                pair_count,
            },
        )
        .unwrap();
    let RegionSetMapUpdatePointCommit::Changed {
        rewritten_existing_roots,
        result_root_ordinal,
        ..
    } = owner
        .install_prepared_map_update_point_with_flat_promotion(
            &domain.lease,
            900,
            roots.into_boxed_slice(),
            receipt,
            Some(promotion),
        )
        .unwrap()
    else {
        panic!("a missing key must update the canonical direct map");
    };
    let map = rewritten_existing_roots[result_root_ordinal];
    (owner, map)
}

fn point_validation_workload(operation: &str, family: &str, len: usize, repetitions: usize) -> u64 {
    assert!(len > 0 && repetitions > 0);
    assert!(matches!(operation, "point" | "direct"));
    assert!(matches!(
        family,
        "inline" | "leased" | "unaligned" | "compound" | "small" | "mixed"
    ));
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let bytes: Arc<[u8]> = Arc::from(vec![0xa5; len.checked_add(1).unwrap()]);
    let base = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domain.vm.clone(),
            (0..33)
                .map(|key| (persistent_small(key), persistent_small(key)))
                .collect(),
        )
        .unwrap(),
    );
    let first_family = if family == "mixed" { "leased" } else { family };
    let families = [
        first_family,
        if family == "mixed" {
            "small"
        } else {
            first_family
        },
    ];
    let mut direct_maps = if operation == "direct" {
        Some(
            families
                .map(|family| point_validation_direct(&domain, &fragments, family, &bytes, len)),
        )
    } else {
        None
    };
    let key = persistent_small(1000);
    let mut digest = 0_u64;
    for index in 0..repetitions {
        let family = families[index % 2];
        let expected = match family {
            "small" => 7,
            "compound" => 3,
            "unaligned" => (len * 8) as u64 - 5,
            _ => (len * 8) as u64,
        };
        let score = if let Some(direct_maps) = direct_maps.as_mut() {
            let (owner, root) = &mut direct_maps[index % 2];
            let mut session = owner
                .start_fragment_root_batch_detach(&domain.lease, vec![*root])
                .unwrap();
            finish_fragment_detach_session_for_test(owner, &domain.lease, &mut session);
            let detached = owner
                .finish_fragment_root_batch_detach(&domain.lease, session)
                .unwrap();
            assert_eq!(detached.report.exported_roots, 1);
            let mut receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
            let installed = receiver
                .install_fragment_root_batch(
                    &domain.lease,
                    Box::new([]),
                    detached.fragment,
                    1,
                    RegionSetFragmentInstallVHeapBase::default(),
                )
                .unwrap();
            let mut selected = None;
            let mut entries = 0;
            receiver
                .with_term_ref(&domain.lease, installed.exported_roots[0], |map| {
                    map.visit_map_entries(|key, value| {
                        entries += 1;
                        if key.as_small() == Some(1000) {
                            selected =
                                Some(point_validation_resident_score(value, family, &bytes, len));
                        }
                        true
                    })
                    .unwrap();
                })
                .unwrap();
            assert_eq!(entries, 34);
            let score = selected.expect("the detached direct map retains the inserted value");
            std::hint::black_box(&receiver);
            score
        } else {
            let value = if family == "small" {
                persistent_small(7)
            } else {
                let shared = point_validation_fragment(&fragments, family, &bytes, len)
                    .into_shared()
                    .unwrap();
                let group = shared.publish_roots().unwrap();
                drop(shared);
                PersistentRoot::from_fragment_group(group, 0).unwrap()
            };
            let original_identity = value.fragment_storage_identity();
            let (updated, changed) = base.put_independent(key.clone(), value).unwrap();
            assert!(changed);
            assert_eq!(updated.len(), 34);
            let value = updated.lookup_root_checked(&key).unwrap().unwrap();
            assert_eq!(value.fragment_storage_identity(), original_identity);
            let score = point_validation_value_score(&value, family, &bytes, len);
            std::hint::black_box(&updated);
            score
        };
        assert_eq!(score, expected);
        digest = digest.wrapping_add(std::hint::black_box(score + 34));
    }
    digest
}

#[test]
fn point_binary_validation_real_point_and_direct_map_consumers_preserve_values() {
    for operation in ["point", "direct"] {
        for (family, len, score) in [
            ("inline", 8, 64),
            ("leased", 65, 520),
            ("unaligned", 65, 515),
            ("compound", 1, 3),
            ("small", 1, 7),
        ] {
            assert_eq!(
                point_validation_workload(operation, family, len, 1),
                score + 34
            );
        }
        assert_eq!(
            point_validation_workload(operation, "mixed", 65, 2),
            520 + 7 + 68
        );
    }
}

#[test]
#[ignore = "ordinary owning-crate point put and direct-map detach fixed-work comparison"]
fn measure_point_binary_validation() {
    let operation = std::env::var("DREAMVM_POINT_OPERATION").unwrap_or_else(|_| "point".into());
    let family = std::env::var("DREAMVM_POINT_FAMILY").unwrap_or_else(|_| "leased".into());
    let parameter = |name: &str, default| {
        std::env::var(name)
            .map(|value| value.parse::<usize>().unwrap())
            .unwrap_or(default)
    };
    let len = parameter("DREAMVM_POINT_BYTES", 65536);
    let repetitions = parameter("DREAMVM_POINT_REPS", 100);
    let digest = point_validation_workload(&operation, &family, len, repetitions);
    eprintln!(
        "point_binary_validation operation={operation} family={family} bytes={len} repetitions={repetitions} digest={digest}"
    );
}

#[test]
fn hybrid_detach_selects_each_inventoried_head_when_base_versions_share_overlay() {
    let domain = Domain::new();
    let base = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domain.vm.clone(),
            vec![
                (persistent_small(1), persistent_small(10)),
                (persistent_small(2), persistent_small(20)),
            ],
        )
        .unwrap(),
    );
    let overlay_hash = base.map_update_hash_for_test(&persistent_small(3)).unwrap();
    let old = hybrid_hamt_descriptor_for_store_origin_hash(Arc::clone(&base), 2, 1, overlay_hash);
    let old_descriptor = old.descriptor.as_ref().unwrap();
    let (removed, changed, _) = base.persistent_term_remove(&persistent_small(1)).unwrap();
    assert!(changed);
    // This is the validated BaseRemove publication shape: a new base Store
    // and distinct head retain exactly the original overlay and semantic plan.
    let new = FreshHamtDescriptorInput {
        slot_index: 3,
        descriptor: Some(HamtDescriptor::relocated(
            Arc::new(removed),
            HamtSemanticAuthority::Hybrid {
                plan: Arc::clone(old_descriptor.semantic_plan()),
            },
            Arc::clone(&old_descriptor.origins),
            BinaryLeaseGeneration::Young,
        )),
    };
    let complete_old = base
        .put_independent(persistent_small(3), persistent_small(30))
        .unwrap()
        .0;
    let old_key = PersistentRoot::from_nested_store_edge(PersistentNestedStoreEdge::from_shared(
        Arc::new(complete_old),
    ));
    let parent_base = Arc::new(PersistentMapStore::new_hamt_dynamic(domain.vm.clone()));
    let parent_hash = parent_base.map_update_hash_for_test(&old_key).unwrap();
    let parent = hybrid_hamt_descriptor_for_store_origin_hash(parent_base, 4, 2, parent_hash);
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(ResidentDescriptorInput::MapOrigin(
                    ResidentMapOriginDescriptor::new([
                        ExecutionWord::small(3).unwrap(),
                        ExecutionWord::small(30).unwrap(),
                    ]),
                )),
                Some(ResidentDescriptorInput::MapOrigin(
                    ResidentMapOriginDescriptor::new([external_word(3), external_word(4)]),
                )),
            ]
            .into_boxed_slice(),
            hamt_descriptors: vec![old, new, parent].into_boxed_slice(),
            descriptor_capacity: 5,
        },
    )
    .unwrap();
    let old = owner.map_update_hamt_descriptor(external_word(3)).unwrap();
    let new = owner.map_update_hamt_descriptor(external_word(4)).unwrap();
    assert!(Arc::ptr_eq(&old.origins, &new.origins));
    assert!(!Arc::ptr_eq(&old.store, &new.store));
    assert_eq!(
        rooted_hash_for_detach_test(&owner, &domain, external_word(3)),
        parent_hash
    );
    let assert_pairs = |receiver: &RegionSetOwner, root, expected: &[(i64, i64)]| {
        let actual: Vec<_> = resident_map_pairs(receiver, root)
            .into_iter()
            .map(|(key, value)| {
                let (DecodedExecutionWord::Small(key), DecodedExecutionWord::Small(value)) =
                    (key.decode().unwrap(), value.decode().unwrap())
                else {
                    panic!("the version fixture has exact small keys and values");
                };
                (key, value)
            })
            .collect();
        assert_eq!(actual.as_slice(), expected);
    };
    for bounded in [false, true] {
        let roots = vec![
            external_word(5),
            external_word(3),
            external_word(4),
            external_word(3),
        ];
        let detached = if bounded {
            let mut session = owner
                .start_fragment_root_batch_detach(&domain.lease, roots)
                .unwrap();
            finish_fragment_detach_session_for_test(&mut owner, &domain.lease, &mut session);
            owner
                .finish_fragment_root_batch_detach(&domain.lease, session)
                .unwrap()
        } else {
            owner
                .detach_fragment_root_batch(&domain.lease, &roots)
                .unwrap()
        };
        let mut receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let installed = receiver
            .install_fragment_root_batch(
                &domain.lease,
                Box::new([]),
                detached.fragment,
                4,
                RegionSetFragmentInstallVHeapBase::default(),
            )
            .unwrap();
        let roots = installed.exported_roots;
        assert_eq!(
            roots[1], roots[3],
            "one original head repeated remains one copied object"
        );
        assert_ne!(roots[1], roots[2]);
        assert_pairs(&receiver, roots[1], &[(1, 10), (2, 20), (3, 30)]);
        assert_pairs(&receiver, roots[2], &[(2, 20), (3, 30)]);
        assert_pairs(
            &receiver,
            resident_map_pairs(&receiver, roots[0])[0].0,
            &[(1, 10), (2, 20), (3, 30)],
        );
        assert_pairs(
            &receiver,
            resident_map_pairs(&receiver, roots[0])[0].1,
            &[(2, 20), (3, 30)],
        );
        receiver.close();
    }
    owner.close();
}

fn run_fragment_head_memo_case(
    heads: usize,
    shared: bool,
    nested: bool,
    repetitions: usize,
    refuse_first: bool,
) -> (u64, usize) {
    assert!(heads > 0 && repetitions > 0);
    let domain = Domain::new();
    let child = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domain.vm.clone(),
            vec![(persistent_small(7), persistent_small(70))],
        )
        .unwrap(),
    );
    let mut sender = if nested {
        let hash = child
            .map_update_hash_for_test(&PersistentRoot::from_nested_store_edge(
                PersistentNestedStoreEdge::from_shared(Arc::clone(&child)),
            ))
            .unwrap();
        let empty = Arc::new(PersistentMapStore::new_hamt_dynamic(domain.vm.clone()));
        let mut hamts = (0..heads)
            .map(|index| hamt_descriptor_for_store(&child, heads + index))
            .collect::<Vec<_>>();
        hamts.extend((0..heads).map(|index| {
            hybrid_hamt_descriptor_for_store_origin_hash(
                Arc::clone(&empty),
                heads * 2 + index,
                u32::try_from(index + 1).unwrap(),
                hash,
            )
        }));
        RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young: FreshDirectInput::empty(),
                old: FreshDirectInput::empty(),
                resident_descriptors: (0..heads)
                    .map(|index| {
                        Some(ResidentDescriptorInput::MapOrigin(
                            ResidentMapOriginDescriptor::new(
                                [external_word(u32::try_from(heads + index + 1).unwrap()); 2],
                            ),
                        ))
                    })
                    .collect::<Vec<_>>()
                    .into_boxed_slice(),
                hamt_descriptors: hamts.into_boxed_slice(),
                descriptor_capacity: heads * 3,
            },
        )
        .unwrap()
    } else {
        RegionSetOwner::build(&domain.lease, hamt_only_input(&child, heads, heads)).unwrap()
    };
    let roots = (0..heads)
        .flat_map(|index| {
            let index = if shared { 0 } else { index };
            if nested {
                [
                    external_word(u32::try_from(heads * 2 + index + 1).unwrap()),
                    external_word(u32::try_from(heads + index + 1).unwrap()),
                ]
            } else {
                [external_word(u32::try_from(index + 1).unwrap()); 2]
            }
        })
        .collect::<Vec<_>>();
    let mut digest = 0u64;
    let before = test_lifecycle();
    for repetition in 0..repetitions {
        let mut session = sender
            .start_fragment_root_batch_detach(&domain.lease, roots.clone())
            .unwrap();
        finish_fragment_detach_session_for_test(&mut sender, &domain.lease, &mut session);
        let detached = sender
            .finish_fragment_root_batch_detach(&domain.lease, session)
            .unwrap();
        let mut receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let detached = if refuse_first && repetition == 0 {
            let receiver_before = owner_projection_state(&receiver);
            let sender_before = owner_projection_state(&sender);
            let failure = receiver
                .install_fragment_root_batch_with_fault(
                    &domain.lease,
                    Box::new([]),
                    detached.fragment,
                    roots.len(),
                    RegionSetFragmentInstallVHeapBase::default(),
                    FragmentHeapCopyFaultPoint::AfterPlanning,
                )
                .unwrap_err();
            assert!(!failure.retirement_incident);
            assert_eq!(owner_projection_state(&receiver), receiver_before);
            assert_eq!(owner_projection_state(&sender), sender_before);
            let mut retry = sender
                .start_fragment_root_batch_detach(&domain.lease, roots.clone())
                .unwrap();
            finish_fragment_detach_session_for_test(&mut sender, &domain.lease, &mut retry);
            sender
                .finish_fragment_root_batch_detach(&domain.lease, retry)
                .unwrap()
        } else {
            detached
        };
        let installed = receiver
            .install_fragment_root_batch(
                &domain.lease,
                Box::new([]),
                detached.fragment,
                roots.len(),
                RegionSetFragmentInstallVHeapBase::default(),
            )
            .unwrap();
        let mut seen = std::collections::HashSet::new();
        for pair in installed.exported_roots.chunks_exact(2) {
            let child_word = pair[1];
            if nested {
                assert_eq!(
                    resident_map_pairs(&receiver, pair[0]),
                    [(child_word, child_word)]
                );
            } else {
                assert_eq!(pair[0], child_word);
            }
            if !shared {
                assert!(
                    seen.insert(child_word.raw()),
                    "independent heads stay distinct"
                );
            } else {
                assert_eq!(child_word, installed.exported_roots[1]);
            }
            assert_eq!(
                resident_map_pairs(&receiver, child_word),
                vec![(
                    ExecutionWord::small(7).unwrap(),
                    ExecutionWord::small(70).unwrap(),
                )]
            );
            digest = digest.wrapping_add(77);
        }
        receiver.close();
    }
    sender.close();
    let comparisons =
        test_lifecycle().fragment_nested_memo_comparisons - before.fragment_nested_memo_comparisons;
    assert_eq!(digest, 77 * heads as u64 * repetitions as u64);
    (digest, comparisons)
}

#[test]
fn fragment_head_memo_preserves_independent_and_repeated_heads() {
    for heads in [1, 32, 64, 65, 1024] {
        for shared in [false, true] {
            for nested in [false, true] {
                let (_, comparisons) = run_fragment_head_memo_case(heads, shared, nested, 1, false);
                #[cfg(feature = "test-observability")]
                eprintln!(
                    "head_memo_work heads={heads} shared={shared} nested={nested} comparisons={comparisons}"
                );
                #[cfg(feature = "test-observability")]
                assert!(
                    comparisons <= 64 * 64 + heads * 32,
                    "memo comparisons have a bounded prefix and linear tail: {heads}/{comparisons}"
                );
                #[cfg(not(feature = "test-observability"))]
                let _ = comparisons;
            }
        }
    }
}

fn run_fragment_head_memo_bindings(heads: usize, repetitions: usize) -> u64 {
    let domain = Domain::new();
    let child = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domain.vm.clone(),
            vec![(persistent_small(7), persistent_small(70))],
        )
        .unwrap(),
    );
    let outer = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domain.vm.clone(),
            vec![(
                persistent_small(1),
                PersistentRoot::from_nested_store_edge(PersistentNestedStoreEdge::from_shared(
                    child,
                )),
            )],
        )
        .unwrap(),
    );
    let fragment = seal_nested_store_owned_fragment(
        &domain.lease,
        &PersistentNestedStoreEdge::from_shared(outer),
    )
    .unwrap()
    .0
    .into_shared()
    .unwrap();
    let root = fragment
        .publish_roots()
        .unwrap()
        .into_roots()
        .pop()
        .unwrap();
    let mut digest = 0;
    for _ in 0..repetitions {
        let mut values = Vec::new();
        for _ in 0..heads {
            let bound = PersistentRoot::from_persistent_term_value(
                root.clone(),
                None,
                persistent_small(0),
                None,
            );
            values.push(bound.clone().into_persistent_term_owned().ok().unwrap());
            values.push(bound.into_persistent_term_owned().ok().unwrap());
        }
        // The same physical parent without a persistent binding is a separate
        // memo domain from every Some(binding) above.
        let unbound = PersistentRoot::from_owned_semantic_fragment(root.clone());
        values.push(unbound.clone().into_persistent_term_owned().ok().unwrap());
        values.push(unbound.into_persistent_term_owned().ok().unwrap());
        let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
            values,
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        )
        .unwrap();
        let mut receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let installed = receiver
            .install_prepared_same_vm_owned_term_import_batch(
                &domain.lease,
                Box::new([]),
                prepared,
                RegionSetFragmentInstallVHeapBase::default(),
            )
            .unwrap();
        let mut children = std::collections::HashSet::new();
        for pair in installed.exported_roots.chunks_exact(2) {
            assert_eq!(
                pair[0], pair[1],
                "one retained binding reuses its original source"
            );
            let parent_pairs = resident_map_pairs(&receiver, pair[0]);
            assert_eq!(parent_pairs.len(), 1);
            let child = parent_pairs[0].1;
            assert!(
                children.insert(child.raw()),
                "distinct binding Arcs cannot merge nested maps"
            );
            assert_eq!(
                resident_map_pairs(&receiver, child),
                vec![(
                    ExecutionWord::small(7).unwrap(),
                    ExecutionWord::small(70).unwrap(),
                )]
            );
            digest += 77;
        }
        receiver.close();
    }
    assert_eq!(digest, 77 * (heads + 1) as u64 * repetitions as u64);
    digest
}

#[test]
fn fragment_head_memo_refusal_keeps_original_owners_and_retries() {
    run_fragment_head_memo_case(32, false, true, 1, true);
}

#[test]
fn fragment_head_memo_qualifies_exact_retained_bindings() {
    for heads in [1, 32] {
        run_fragment_head_memo_bindings(heads, 1);
    }
}

#[test]
#[ignore = "matched whole detach/import workload for external fixed-counter runs"]
fn measure_fragment_head_memo() {
    let parameter = |name: &str, default: usize| {
        std::env::var(name)
            .ok()
            .map(|value| value.parse::<usize>().unwrap())
            .unwrap_or(default)
    };
    let heads = parameter("DREAMVM_HEAD_MEMO_HEADS", 1024);
    let repetitions = parameter("DREAMVM_HEAD_MEMO_REPS", 10);
    let shared = parameter("DREAMVM_HEAD_MEMO_SHARED", 0) != 0;
    let nested = parameter("DREAMVM_HEAD_MEMO_NESTED", 0) != 0;
    let bindings = parameter("DREAMVM_HEAD_MEMO_BINDINGS", 0) != 0;
    let digest = if bindings {
        run_fragment_head_memo_bindings(heads, repetitions)
    } else {
        run_fragment_head_memo_case(heads, shared, nested, repetitions, false).0
    };
    std::hint::black_box(digest);
    println!(
        "heads={heads} repetitions={repetitions} shared={shared} nested={nested} bindings={bindings} digest={digest}"
    );
}
#[test]
fn retained_binary_pair_has_equal_full_hash_and_distinct_exact_order() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let left = builder.binary(OwnedBinaryBytes::from_vec(vec![0; 16]))?;
        let right_bytes = [
            1_u64.to_be_bytes(),
            13_273_473_002_673_812_088_u64.to_be_bytes(),
        ]
        .concat();
        let right = builder.binary(OwnedBinaryBytes::from_vec(right_bytes))?;
        let pair = builder.tuple(&[left, right])?;
        builder.select_result(pair)
    })
    .unwrap()
    .prepare_same_vm_module_literal_term_build(
        crate::PreparedModuleLiteralValueBatch::empty(),
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
    )
    .unwrap();
    let commit = owner
        .install_prepared_same_vm_module_literal_term_build(
            &domain.lease,
            Box::new([]),
            plan,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let mut left = ExecutionWord::nil();
    let mut right = ExecutionWord::nil();
    assert!(
        owner
            .project_owner_tuple_element_into(commit.exported_root, 0, &mut left)
            .unwrap()
    );
    assert!(
        owner
            .project_owner_tuple_element_into(commit.exported_root, 1, &mut right)
            .unwrap()
    );
    owner
        .with_owner_term_ref_pair(left, right, |left, right| {
            assert!(!left.exact_equal(&right).unwrap());
            assert_eq!(left.exact_hash().unwrap(), right.exact_hash().unwrap());
            assert_eq!(left.total_cmp(&right).unwrap(), core::cmp::Ordering::Less);
            assert_eq!(
                right.total_cmp(&left).unwrap(),
                core::cmp::Ordering::Greater
            );
        })
        .unwrap();
    owner.close();
}

#[test]
fn selected_union_projection_keeps_large_physical_flat_maps_on_fallback() {
    let domain = Domain::new();
    let sizes = [0, 32, 33, 96];
    let descriptors = sizes
        .into_iter()
        .map(|pairs| {
            Some(ResidentDescriptorInput::FlatMap(
                ResidentFlatMapDescriptor::new(
                    pairs,
                    FlatMapPhysicalOrder::CanonicalAtBuild,
                    (0..pairs)
                        .flat_map(|key| {
                            [
                                ExecutionWord::small(key as i64).unwrap(),
                                ExecutionWord::small((key + 1) as i64).unwrap(),
                            ]
                        })
                        .collect::<Vec<_>>()
                        .into_boxed_slice(),
                )
                .unwrap(),
            ))
        })
        .collect::<Vec<_>>()
        .into_boxed_slice();
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: descriptors,
            hamt_descriptors: Box::new([]),
            descriptor_capacity: sizes.len(),
        },
    )
    .unwrap();
    for (index, pairs) in sizes.into_iter().enumerate() {
        owner
            .with_owner_term_ref(external_word(index as u32 + 1), |term| {
                assert_eq!(term.class().unwrap(), LexicalTermClass::Map { pairs });
                for reverse in [false, true] {
                    assert!(matches!(
                        term.prepare_map_iteration_run([u64::MAX; 2], reverse)
                            .unwrap(),
                        PreparedResidentMapIterationSelection::Flat
                    ));
                }
            })
            .unwrap();
    }
    owner.close();
}

#[test]
fn selected_union_snapshot_rebinds_pending_overlay_roots_and_run_after_collection() {
    let domain = Domain::new();
    let qualification = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&EtfTerm::Nil)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let capability = qualification.lexical_semantic_capability();
    let store = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domain.vm.clone(),
            (100..133)
                .map(|n| (persistent_small(n), persistent_small(n + 1)))
                .collect(),
        )
        .unwrap(),
    );
    let overlay_hash = store
        .map_update_hash_for_test(&persistent_small(7))
        .unwrap();
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![Some(ResidentDescriptorInput::MapOrigin(
                ResidentMapOriginDescriptor::new([
                    ExecutionWord::small(7).unwrap(),
                    ExecutionWord::small(70).unwrap(),
                ]),
            ))]
            .into_boxed_slice(),
            hamt_descriptors: vec![hybrid_hamt_descriptor_for_store_origin_hash(
                Arc::clone(&store),
                1,
                1,
                overlay_hash,
            )]
            .into_boxed_slice(),
            descriptor_capacity: 2,
        },
    )
    .unwrap();
    let mut roots = vec![external_word(2)];
    let mut path = [0; 2];
    let run = loop {
        let run = owner
            .with_owner_term_ref(roots[0], |term| {
                let PreparedResidentMapIterationSelection::Run(run) =
                    term.prepare_map_iteration_run(path, false).unwrap()
                else {
                    panic!("the selected HAMT path names a real run")
                };
                run
            })
            .unwrap();
        if run.overlay_len() != 0 {
            break run;
        }
        path = run.next_path().expect("the overlay key is in the union");
    };
    assert_eq!(run.stored_hash(), Some(overlay_hash));
    let store_edges = Arc::strong_count(&store);
    for collect in [true, false] {
        let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
        assert_eq!(
            workspace.configure_resident_map_iteration_entry(211, 0, &run, true, 1),
            Err(PreparedMapUpdateSemanticPlanRejection::Candidate)
        );
        assert!(workspace.is_clear());
        workspace
            .configure_resident_map_iteration_entry(211, 0, &run, true, 0)
            .unwrap();
        let mut rejected_bind = false;
        let mut collected = !collect;
        let PreparedResidentMapSnapshotProgress::Ready {
            entry, has_more, ..
        } = finish_resident_snapshot_entry_for_test(
            &mut owner,
            &domain.lease,
            &capability,
            211,
            &mut workspace,
            &mut roots,
            0,
            RegionSetPersistentMapSnapshotDirection::Forward,
            RegionSetPersistentMapSnapshotRole::Association,
            PreparedResidentMapSnapshotOrder::Representation,
            &mut rejected_bind,
            &mut collected,
        )
        else {
            panic!("one selected overlay entry must become ready");
        };
        assert!(!has_more);
        assert!(collected && rejected_bind);
        assert_eq!(
            roots[entry.key_role().unwrap()].decode(),
            Ok(DecodedExecutionWord::Small(7))
        );
        assert_eq!(
            roots[entry.value_role().unwrap()].decode(),
            Ok(DecodedExecutionWord::Small(70))
        );
        assert!(matches!(
            finish_resident_snapshot_entry_for_test(
                &mut owner,
                &domain.lease,
                &capability,
                211,
                &mut workspace,
                &mut roots,
                1,
                RegionSetPersistentMapSnapshotDirection::Forward,
                RegionSetPersistentMapSnapshotRole::Association,
                PreparedResidentMapSnapshotOrder::Representation,
                &mut rejected_bind,
                &mut collected,
            ),
            PreparedResidentMapSnapshotProgress::End { .. }
        ));
        workspace.clear();
        assert!(workspace.is_clear());
        roots.truncate(1);
    }
    assert_eq!(
        Arc::strong_count(&store),
        store_edges,
        "run and cancelled workspaces retain no Store owner"
    );
    drop(run);
    owner.close();
}

#[test]
fn selected_union_stored_compound_hash_matches_retained_key_in_base_and_overlay() {
    let domain = Domain::new();
    let child = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domain.vm.clone(),
            vec![
                (persistent_small(2), persistent_small(20)),
                (persistent_small(1), persistent_small(10)),
            ],
        )
        .unwrap(),
    );
    let nested = PersistentRoot::from_nested_store_edge(PersistentNestedStoreEdge::from_shared(
        Arc::clone(&child),
    ));
    for overlay in [false, true] {
        let mut pairs: Vec<_> = (100..132)
            .map(|n| (persistent_small(n), persistent_small(n + 1)))
            .collect();
        if !overlay {
            pairs.push((nested.clone(), persistent_small(99)));
        }
        let parent = Arc::new(
            PersistentMapStore::from_hamt_pairs_last_wins(domain.vm.clone(), pairs).unwrap(),
        );
        let hash = parent.map_update_hash_for_test(&nested).unwrap();
        let parent_descriptor = if overlay {
            hybrid_hamt_descriptor_for_store_origin_hash(Arc::clone(&parent), 2, 1, hash)
        } else {
            hamt_descriptor_for_store(&parent, 2)
        };
        let owner = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young: FreshDirectInput::empty(),
                old: FreshDirectInput::empty(),
                resident_descriptors: vec![Some(ResidentDescriptorInput::MapOrigin(
                    ResidentMapOriginDescriptor::new([
                        external_word(2),
                        ExecutionWord::small(99).unwrap(),
                    ]),
                ))]
                .into_boxed_slice(),
                hamt_descriptors: vec![hamt_descriptor_for_store(&child, 1), parent_descriptor]
                    .into_boxed_slice(),
                descriptor_capacity: 3,
            },
        )
        .unwrap();
        let retained_hash = owner
            .with_owner_term_ref(external_word(2), |term| term.exact_hash().unwrap())
            .unwrap();
        assert_eq!(hash, retained_hash);
        let mut path = [0; 2];
        let selected = loop {
            let run = owner
                .with_owner_term_ref(external_word(3), |term| {
                    let PreparedResidentMapIterationSelection::Run(run) =
                        term.prepare_map_iteration_run(path, false).unwrap()
                    else {
                        panic!("the selected HAMT path names a real run")
                    };
                    run
                })
                .unwrap();
            if run.stored_hash() == Some(retained_hash) {
                break run;
            }
            path = run.next_path().expect("the nested-map key is in the union");
        };
        assert_eq!(selected.base_len(), usize::from(!overlay));
        assert_eq!(selected.overlay_len(), usize::from(overlay));
        if !overlay {
            let descriptor = owner.map_update_hamt_descriptor(external_word(3)).unwrap();
            let PreparedResidentMapIterationSource::Hybrid {
                base: Some(checkpoint),
                ..
            } = selected.source
            else {
                panic!("the Store base retains its selected checkpoint");
            };
            let PersistentMapSnapshotBorrowedSelection::Selected {
                key,
                value,
                checkpoint: observed,
                ..
            } = descriptor
                .store
                .iteration_selected_entry(checkpoint)
                .unwrap()
            else {
                panic!("a selected base checkpoint must project directly");
            };
            assert_eq!(
                observed,
                PersistentMapSnapshotCheckpoint::SelectedHamt(checkpoint)
            );
            assert_eq!(
                descriptor.store.map_update_hash_for_test(key).unwrap(),
                retained_hash
            );
            assert_eq!(value.as_inline().unwrap().as_small(), Some(99));
            assert!(matches!(
                descriptor
                    .store
                    .prepare_representation_snapshot_import(
                        observed,
                        PersistentMapSnapshotDirection::Forward,
                        PersistentMapSnapshotRole::Association,
                    )
                    .unwrap(),
                PersistentMapSnapshotSelection::Selected {
                    has_more: false,
                    ..
                }
            ));
        }
        owner.close();
    }
}

#[test]
fn copied_literal_map_heads_remain_distinct_after_fragment_import() {
    let domain = Domain::new();
    let literal = EtfTerm::Map(
        (0_u8..40)
            .map(|key| (EtfTerm::SmallInteger(key), EtfTerm::SmallInteger(key)))
            .collect(),
    );
    let cohort = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&literal)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let area = cohort
        .resident_literal_area()
        .expect("the module image owns the source literal area")
        .clone();
    area.enable_admission().unwrap();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let installed = owner
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([]),
            prepare_module_literal_batch(&cohort, &[0], &domain.lease),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let root = installed.exported_roots[0];
    {
        let source = LiveB5Source::open_region_set_detach(&owner).unwrap();
        assert_eq!(source.descriptor.cold_len, 1);
        let DecodedExecutionWord::External(reference) = root.decode().unwrap() else {
            panic!("a published module map uses its area's cold binding");
        };
        let (_, bound_area) = source
            .literal_area_binding(reference, RelocationWordLocation::Root(0))
            .unwrap();
        assert!(bound_area.same_source(&area));
        let coordinate = bound_area
            .resolve_external_root(reference)
            .expect("the checked word names the public map root");
        assert_eq!(bound_area.root_coordinate(0), Some(coordinate));
    }
    for copy_literals in [false, true] {
        let live = LiveB5Source::open(&owner).unwrap();
        let source = RegionSetDetachSource::Resident(&live);
        let roots = [RegionSetDetachSelection::Resident(root); 2];
        let faults = RegionSetFragmentDetachFaultSelector::default();
        let traversal = trace_region_set_detach_source(
            capture_allocator(),
            source,
            roots.iter().copied(),
            faults,
            copy_literals,
            None,
        )
        .unwrap();
        let detached = seal_region_set_detach_borrowed_source(
            source,
            RegionSetDetachPublication::Resident(&domain.lease),
            roots.iter().copied(),
            traversal,
            faults,
        )
        .unwrap();
        let destination = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let transit = destination
            .prepare_fragment_heap_copy_transit(&domain.lease, detached.fragment)
            .unwrap();
        let imported = destination
            .install_fragment_copy(&domain.lease, Box::new([]), transit)
            .unwrap_or_else(|_| panic!("literal head occurrence import"));
        assert_eq!(
            imported.exported_roots[0] == imported.exported_roots[1],
            !copy_literals
        );
        imported
            .owner
            .with_owner_term_ref_pair(
                imported.exported_roots[0],
                imported.exported_roots[1],
                |left, right| {
                    assert!(left.exact_equal(&right).unwrap());
                },
            )
            .unwrap();
        imported.owner.close();
    }
    owner.close();
}

#[test]
fn literal_area_private_hamt_links_stay_out_of_public_values() {
    let domain = Domain::new();
    let map = EtfTerm::Map(
        (0_u8..40)
            .map(|key| (EtfTerm::SmallInteger(key), EtfTerm::SmallInteger(key + 1)))
            .collect(),
    );
    let tuple = EtfTerm::Tuple(vec![EtfTerm::SmallInteger(1), EtfTerm::SmallInteger(2)]);
    let literal = EtfTerm::Tuple(vec![map, tuple]);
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
        .expect("the activation retains one immutable literal area")
        .enable_admission()
        .unwrap();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let installed = owner
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([]),
            prepare_module_literal_batch(&cohort, &[0], &domain.lease),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let root = installed.exported_roots[0];
    let (map_root, tuple_root) = owner
        .with_owner_term_ref(root, |term| {
            (
                term.tuple_element_word(0).unwrap().unwrap(),
                term.tuple_element_word(1).unwrap().unwrap(),
            )
        })
        .unwrap();
    assert_eq!(resident_map_pairs(&owner, map_root).len(), 40);
    owner
        .with_owner_term_ref(tuple_root, |term| {
            assert_eq!(term.tuple_arity().unwrap(), Some(2));
        })
        .unwrap();

    let private_word = {
        let source = LiveB5Source::open_region_set_detach(&owner).unwrap();
        let DecodedExecutionWord::External(map_reference) = map_root.decode().unwrap() else {
            panic!("the nested map retains its exact public area coordinate");
        };
        let root_location = RelocationWordLocation::Root(0);
        let root_kind =
            LiteralAreaMapAllocationView::public_root_kind(&source, map_reference, root_location)
                .unwrap()
                .expect("the public literal root is a map head");
        assert!(matches!(
            root_kind,
            DirectMapAllocationKind::HamtHead { .. }
        ));
        let head =
            LiteralAreaMapAllocationView::at(&source, map_reference, root_kind, root_location)
                .unwrap();
        let LiteralAreaMapAllocationField::PrivateMapLink {
            reference: private_reference,
            kind: private_kind,
        } = head.field_at(3, root_location).unwrap().unwrap()
        else {
            panic!("HAMT head children remain typed private links");
        };
        let private = LiteralAreaMapAllocationView::at(
            &source,
            private_reference,
            private_kind,
            root_location,
        )
        .unwrap();
        assert_eq!(private.generation(), head.generation());
        assert!(
            source
                .literal_area_binding(private_reference, root_location)
                .is_err()
        );
        assert!(
            source
                .literal_area_map_binding(private_reference, private_kind, root_location)
                .is_ok()
        );

        let DecodedExecutionWord::External(tuple_reference) = tuple_root.decode().unwrap() else {
            panic!("the ordinary tuple remains a public area value");
        };
        assert!(
            LiteralAreaMapAllocationView::at(
                &source,
                tuple_reference,
                DirectMapAllocationKind::Collision { entry_count: 2 },
                root_location,
            )
            .is_err()
        );
        ExecutionWord::external(
            private_reference.kind(),
            private_reference.owner_slot(),
            private_reference.word_offset(),
        )
        .unwrap()
    };
    assert!(owner.with_owner_term_ref(private_word, |_| ()).is_err());
    drop(installed.literal_area_admissions);
    owner.close();
}

#[test]
fn persistent_detach_joins_flat_map_heads_inside_hybrid_fields() {
    for child_first in [false, true] {
        check_flat_map_head_detach(40, child_first, false, false, false);
    }
}

#[test]
fn persistent_detach_keeps_literal_flat_map_occurrence_copying() {
    for child_first in [false, true] {
        check_flat_map_head_detach(2, child_first, true, false, false);
    }
}

#[test]
fn persistent_detach_counts_only_visited_literal_hamt_roots() {
    for child_first in [false, true] {
        check_flat_map_head_detach(40, child_first, true, false, false);
    }
}

#[test]
fn persistent_detach_keeps_runtime_flat_map_literal_descendant_copying() {
    for child_first in [false, true] {
        check_flat_map_head_detach(2, child_first, false, true, false);
    }
}

#[test]
fn persistent_detach_keeps_small_flat_geometry_and_order() {
    for pair_count in [2, 32] {
        for child_first in [false, true] {
            check_flat_map_head_detach(pair_count, child_first, false, false, true);
        }
    }
}

fn check_flat_map_head_detach(
    pair_count: usize,
    child_first: bool,
    literal: bool,
    literal_descendant: bool,
    small_control: bool,
) {
    let domain = Domain::new();
    let mut sender = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let mut sender_roots = Vec::new();
    let parent_index = append_canonical_direct_map(&mut sender, &domain, &mut sender_roots, &[]);
    let pairs = (1..=pair_count as i64)
        .map(|key| (key, key))
        .collect::<Vec<_>>();
    let raw_index;
    let twin_index;

    if literal {
        twin_index = append_canonical_direct_map(&mut sender, &domain, &mut sender_roots, &pairs);
        let map = EtfTerm::Map(
            (1..=pair_count as u8)
                .map(|key| (EtfTerm::SmallInteger(key), EtfTerm::SmallInteger(key)))
                .collect(),
        );
        let cohort = domain
            .lease
            .activate_module_literal_image(
                &[ModuleLiteralInput::etf(&map)],
                module_literal_activation_identity(),
                |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
            )
            .unwrap();
        // The selected map must retain its literal-area binding so persistent
        // detach sees two occurrences of the same literal head.
        cohort
            .resident_literal_area()
            .expect("the activated map has one immutable literal area")
            .enable_admission()
            .unwrap();
        let imported = sender
            .install_prepared_same_vm_module_literal_batch(
                &domain.lease,
                sender_roots.clone().into_boxed_slice(),
                prepare_module_literal_batch(&cohort, &[0], &domain.lease),
                RegionSetFragmentInstallVHeapBase::default(),
            )
            .unwrap();
        if let Some(rewritten) = imported.rewritten_existing_roots {
            sender_roots = rewritten.into_vec();
        }
        raw_index = sender_roots.len();
        sender_roots.push(imported.exported_roots[0]);
    } else if literal_descendant {
        let leaf = EtfTerm::Tuple(vec![EtfTerm::SmallInteger(7)]);
        let cohort = domain
            .lease
            .activate_module_literal_image(
                &[ModuleLiteralInput::etf(&leaf)],
                module_literal_activation_identity(),
                |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
            )
            .unwrap();
        let area = cohort
            .resident_literal_area()
            .expect("the module owns one immutable literal area")
            .clone();
        // This fixture models a runtime-published literal. Persistent detach
        // must copy each occurrence of its borrowed descendant independently.
        area.enable_admission().unwrap();
        let imported = sender
            .install_prepared_same_vm_module_literal_batch(
                &domain.lease,
                sender_roots.clone().into_boxed_slice(),
                prepare_module_literal_batch(&cohort, &[0], &domain.lease),
                RegionSetFragmentInstallVHeapBase::default(),
            )
            .unwrap();
        let source = LiveB5Source::open_region_set_detach(&sender).unwrap();
        let DecodedExecutionWord::External(reference) =
            imported.exported_roots[0].decode().unwrap()
        else {
            panic!("a published literal descendant uses its area binding");
        };
        let (_, bound_area) = source
            .literal_area_binding(reference, RelocationWordLocation::Root(0))
            .unwrap();
        assert!(bound_area.same_source(&area));
        let coordinate = bound_area
            .resolve_external_root(reference)
            .expect("the leaf resolves to its exact public area object");
        assert_eq!(bound_area.root_coordinate(0), Some(coordinate));
        if let Some(rewritten) = imported.rewritten_existing_roots {
            sender_roots = rewritten.into_vec();
        }
        let leaf_index = sender_roots.len();
        sender_roots.push(imported.exported_roots[0]);
        let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
            let leaf = builder.existing(roots.get(0).unwrap())?;
            let first = builder.small(1)?;
            let second = builder.small(2)?;
            let pairs = [(first, leaf), (second, leaf)];
            let budget = || {
                CanonicalMapBuildBudget::new(
                    2,
                    3,
                    100_000,
                    MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES,
                )
            };
            let raw = builder.canonical_map(&pairs, budget())?;
            let twin = builder.canonical_map(&pairs, budget())?;
            let maps = builder.tuple(&[raw, twin])?;
            builder.select_result(maps)
        })
        .unwrap()
        .prepare_same_vm_process_term_build(
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            TermBuildRootMap::from_complete_inventory_ordinals(
                sender_roots.len(),
                Box::new([leaf_index]),
            )
            .unwrap(),
        )
        .unwrap();
        let built = sender
            .install_prepared_term_build(
                &domain.lease,
                sender_roots.clone().into_boxed_slice(),
                RegionSetFragmentInstallVHeapBase::default(),
                plan,
            )
            .unwrap();
        if let Some(rewritten) = built.rewritten_existing_roots {
            sender_roots = rewritten.into_vec();
        }
        let (raw, twin) = sender
            .with_term_ref(&domain.lease, built.exported_root, |maps| {
                (
                    maps.tuple_element_word(0).unwrap().unwrap(),
                    maps.tuple_element_word(1).unwrap().unwrap(),
                )
            })
            .unwrap();
        raw_index = sender_roots.len();
        sender_roots.push(raw);
        twin_index = sender_roots.len();
        sender_roots.push(twin);
    } else {
        raw_index = append_canonical_direct_map(&mut sender, &domain, &mut sender_roots, &pairs);
        twin_index = append_canonical_direct_map(&mut sender, &domain, &mut sender_roots, &pairs);
    }

    let shell_plan = PreparedTermBuildPlan::build(1, |builder, roots| {
        let raw = builder.existing(roots.get(0).unwrap())?;
        let shell = builder.tuple(&[raw])?;
        builder.select_result(shell)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(
            sender_roots.len(),
            Box::new([raw_index]),
        )
        .unwrap(),
    )
    .unwrap();
    let shell = sender
        .install_prepared_term_build(
            &domain.lease,
            sender_roots.clone().into_boxed_slice(),
            RegionSetFragmentInstallVHeapBase::default(),
            shell_plan,
        )
        .unwrap();
    if let Some(rewritten) = shell.rewritten_existing_roots {
        sender_roots = rewritten.into_vec();
    }
    let shell_index = sender_roots.len();
    sender_roots.push(shell.exported_root);
    let key = ExecutionWord::small(41).unwrap();
    let key_index = sender_roots.len();
    sender_roots.push(key);
    let hash = rooted_hash_for_detach_test(&sender, &domain, key);
    let receipt = sender
        .prepare_map_update_point_receipt(
            &domain.lease,
            91,
            parent_index,
            sender_roots[parent_index],
            key_index,
            key,
            shell_index,
            sender_roots[shell_index],
            hash,
            PreparedMapUpdatePointRoute::FlatInsert {
                insertion: 0,
                pair_count: 0,
            },
        )
        .unwrap();
    let RegionSetMapUpdatePointCommit::Changed {
        rewritten_existing_roots: roots,
        result_root_ordinal,
        ..
    } = sender
        .install_prepared_map_update_point(
            &domain.lease,
            91,
            sender_roots.into_boxed_slice(),
            receipt,
        )
        .unwrap()
    else {
        panic!("the absent key updates the direct parent map");
    };
    let parent = roots[result_root_ordinal];
    let (cohort, raw_ordinal, twin_ordinal, parent_ordinal) = if child_first {
        (vec![roots[raw_index], roots[twin_index], parent], 0, 1, 2)
    } else {
        (vec![parent, roots[raw_index], roots[twin_index]], 1, 2, 0)
    };
    let original_words = sender
        .with_term_ref(&domain.lease, roots[raw_index], |map| {
            map.shared_copy_words().unwrap()
        })
        .unwrap();
    let expected_keys = (1..=pair_count as i64).collect::<Vec<_>>();
    let map_keys = |owner: &RegionSetOwner, root| {
        owner.with_owner_term_read_loan(|reader| {
            let source = reader.etf_encode_source(root).unwrap();
            let mut cursor = RegionSetEtfEncodeMapCursor::default();
            let mut keys = Vec::new();
            while let Some((key, _)) = reader.etf_encode_map_next(&source, &mut cursor).unwrap() {
                keys.push(reader.etf_encode_small(&key).unwrap().unwrap());
            }
            keys
        })
    };
    if small_control {
        assert_eq!(map_keys(&sender, roots[raw_index]), expected_keys);
        assert_eq!(original_words, 2 * pair_count as u64 + 4);
    }
    let check_private_roots = literal && pair_count > 32;
    if check_private_roots {
        let mut ordinary_session = sender
            .start_fragment_root_batch_detach(&domain.lease, cohort.clone())
            .unwrap();
        assert!(
            ordinary_session
                .traversal
                .nodes
                .iter()
                .any(|node| node.selection.resident_word().is_err()),
            "the literal HAMT fixture must contain nonresident private nodes"
        );
        let ordinary_declared = ordinary_session.root_count();
        let mut ordinary_observed = 0;
        ordinary_session.visit_roots_mut(|_| ordinary_observed += 1);
        assert_eq!(ordinary_declared, ordinary_observed);
    }

    let mut session = sender
        .start_persistent_term_root_batch_detach(&domain.lease, cohort)
        .unwrap();
    if check_private_roots {
        assert!(
            session
                .traversal
                .nodes
                .iter()
                .any(|node| node.selection.resident_word().is_err()),
            "the literal HAMT fixture must contain nonresident private nodes"
        );
        let persistent_declared = session.root_count();
        let mut persistent_observed = 0;
        session.visit_roots_mut(|_| persistent_observed += 1);
        assert_eq!(persistent_declared, persistent_observed);
    }
    if literal_descendant {
        let source_raw = session.roots[raw_ordinal];
        let node = session
            .traversal
            .nodes
            .iter()
            .find(|node| node.selection.resident_word().ok() == Some(source_raw))
            .unwrap();
        assert_eq!(node.shape, FragmentObjectShape::FlatMap);
        assert!(!node.hybrid, "literal descendants retain the pair copier");
    }
    finish_fragment_detach_session_for_test(&mut sender, &domain.lease, &mut session);
    let detached = sender
        .finish_fragment_root_batch_detach(&domain.lease, session)
        .unwrap();
    let mut receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let exported_roots = if small_control {
        let shared = detached.fragment.into_shared().unwrap();
        let raw_fragment =
            PersistentRoot::from_fragment_group(shared.publish_roots().unwrap(), raw_ordinal)
                .unwrap();
        drop(shared);
        let wrapper = Arc::new(
            PersistentMapStore::from_hamt_pairs_last_wins(
                domain.vm.clone(),
                vec![(persistent_small(0), raw_fragment)],
            )
            .unwrap(),
        );
        let source_owner =
            RegionSetOwner::build(&domain.lease, hamt_only_input(&wrapper, 1, 1)).unwrap();
        source_owner.with_owner_term_read_loan(|reader| {
            let source = reader.etf_encode_source(external_word(1)).unwrap();
            let (_, nested) = reader
                .etf_encode_map_next(&source, &mut RegionSetEtfEncodeMapCursor::default())
                .unwrap()
                .unwrap();
            let mut cursor = RegionSetEtfEncodeMapCursor::default();
            let mut actual = Vec::new();
            while let Some((key, _)) = reader.etf_encode_map_next(&nested, &mut cursor).unwrap() {
                actual.push(reader.etf_encode_small(&key).unwrap().unwrap());
            }
            assert_eq!(
                actual, expected_keys,
                "detached source reads retain the original SmallFlat order"
            );
        });
        let cohort = if child_first {
            vec![roots[raw_index], roots[twin_index], parent]
        } else {
            vec![parent, roots[raw_index], roots[twin_index]]
        };
        let mut receiver_session = sender
            .start_persistent_term_root_batch_detach(&domain.lease, cohort)
            .unwrap();
        finish_fragment_detach_session_for_test(&mut sender, &domain.lease, &mut receiver_session);
        let receiver_detached = sender
            .finish_fragment_root_batch_detach(&domain.lease, receiver_session)
            .unwrap();
        receiver
            .install_fragment_root_batch(
                &domain.lease,
                Box::new([]),
                receiver_detached.fragment,
                3,
                RegionSetFragmentInstallVHeapBase::default(),
            )
            .unwrap()
            .exported_roots
    } else {
        receiver
            .install_fragment_root_batch(
                &domain.lease,
                Box::new([]),
                detached.fragment,
                3,
                RegionSetFragmentInstallVHeapBase::default(),
            )
            .unwrap()
            .exported_roots
    };
    let raw = exported_roots[raw_ordinal];
    let twin = exported_roots[twin_ordinal];
    assert_ne!(raw, twin, "equal independent heads stay distinct");
    let parent_pairs = resident_map_pairs(&receiver, exported_roots[parent_ordinal]);
    assert_eq!(parent_pairs.len(), 1);
    let shell = parent_pairs[0].1;
    let nested = receiver
        .with_term_ref(&domain.lease, shell, |term| {
            term.tuple_element_word(0).unwrap().unwrap()
        })
        .unwrap();
    if !small_control {
        assert_eq!(
            raw == nested,
            !literal,
            "runtime map heads alias while literal heads copy by occurrence"
        );
    }
    for copied in [raw, nested] {
        receiver
            .with_owner_term_ref_pair(copied, twin, |actual, expected| {
                assert!(
                    actual.exact_equal(&expected).unwrap(),
                    "materialization preserves every association"
                );
            })
            .unwrap();
        if small_control {
            assert_eq!(map_keys(&receiver, copied), expected_keys);
            assert_eq!(
                receiver
                    .with_term_ref(&domain.lease, copied, |map| map
                        .shared_copy_words()
                        .unwrap())
                    .unwrap(),
                original_words,
                "SmallFlat semantic size survives detachment"
            );
        }
        if literal_descendant {
            assert_ne!(
                resident_map_pairs(&receiver, copied)[0].1,
                resident_map_pairs(&receiver, copied)[1].1,
                "each repeated literal tuple occurrence receives its own copy"
            );
        }
    }
    if small_control {
        let key = ExecutionWord::small(1).unwrap();
        let value = ExecutionWord::small(999).unwrap();
        let hash = rooted_hash_for_detach_test(&receiver, &domain, key);
        let receipt = receiver
            .prepare_map_update_point_receipt(
                &domain.lease,
                92,
                0,
                raw,
                3,
                key,
                4,
                value,
                hash,
                PreparedMapUpdatePointRoute::FlatReplace {
                    pair: 0,
                    pair_count,
                },
            )
            .unwrap();
        let RegionSetMapUpdatePointCommit::Changed {
            rewritten_existing_roots: retained,
            result_root_ordinal,
            ..
        } = receiver
            .install_prepared_map_update_point(
                &domain.lease,
                92,
                Box::new([raw, nested, twin, key, value, raw]),
                receipt,
            )
            .unwrap()
        else {
            panic!("the existing key changes its value");
        };
        let updated = retained[result_root_ordinal];
        assert_ne!(updated, retained[5]);
        assert_ne!(updated, retained[2]);
        assert_eq!(map_keys(&receiver, updated), expected_keys);
        assert_eq!(
            resident_map_pairs(&receiver, updated)[0]
                .1
                .decode()
                .unwrap(),
            DecodedExecutionWord::Small(999),
        );
        for original in [retained[1], retained[5]] {
            receiver
                .with_owner_term_ref_pair(original, retained[2], |original, twin| {
                    assert!(
                        original.exact_equal(&twin).unwrap(),
                        "updating a head preserves its peers"
                    );
                })
                .unwrap();
        }
    }
}

#[test]
fn flat_binary_probe_bounds_work_and_keeps_canonical_ordinals() {
    let domain = Domain::new();
    let later = atom_registry::intern_atom(&Atom::known("zz_flat_probe"));
    let earlier = atom_registry::intern_atom(&Atom::known("aa_flat_probe"));
    assert!(later.index() < earlier.index());
    let mut children = Vec::new();
    for key in 0..4096 {
        children.push(ExecutionWord::small(key).unwrap());
        children.push(ExecutionWord::small(key + 10_000).unwrap());
    }
    for key in [
        ExecutionWord::atom(later.index()).unwrap(),
        ExecutionWord::atom(earlier.index()).unwrap(),
        ExecutionWord::nil(),
    ] {
        children.push(key);
        children.push(ExecutionWord::small(99).unwrap());
    }
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(ResidentDescriptorInput::FlatMap(
                    ResidentFlatMapDescriptor::new(
                        4099,
                        FlatMapPhysicalOrder::CanonicalAtBuild,
                        children.into_boxed_slice(),
                    )
                    .unwrap(),
                )),
                Some(float(1.0)),
                Some(ResidentDescriptorInput::FlatMap(
                    ResidentFlatMapDescriptor::new(
                        3,
                        FlatMapPhysicalOrder::CanonicalAtBuild,
                        vec![
                            ExecutionWord::small(0).unwrap(),
                            ExecutionWord::nil(),
                            external_word(2),
                            ExecutionWord::nil(),
                            ExecutionWord::nil(),
                            ExecutionWord::nil(),
                        ]
                        .into_boxed_slice(),
                    )
                    .unwrap(),
                )),
            ]
            .into_boxed_slice(),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 3,
        },
    )
    .unwrap();
    {
        let source = LiveB5Source::open_region_set_detach(&owner).unwrap();
        let qualified = LiveRegionSemanticSource::qualified_descriptor(
            &owner,
            &source,
            match external_word(1).decode().unwrap() {
                DecodedExecutionWord::External(reference) => reference,
                _ => unreachable!(),
            },
        )
        .unwrap();
        let ResidentDescriptorView::FlatMap(map) = owner
            .project_descriptor_in_source(qualified, Some(&source))
            .unwrap()
        else {
            panic!("Flat source");
        };
        for (ordinal, expected) in [
            (4095, ExecutionWord::small(4095).unwrap()),
            (4096, ExecutionWord::atom(earlier.index()).unwrap()),
            (4097, ExecutionWord::atom(later.index()).unwrap()),
            (4098, ExecutionWord::nil()),
        ] {
            assert_eq!(
                LiveRegionSemanticSource::flat_map_field_word(map, ordinal).unwrap(),
                expected
            );
        }
        assert_eq!(
            LiveRegionSemanticSource::flat_map_field_word(map, 4099 + 4095).unwrap(),
            ExecutionWord::small(14_095).unwrap()
        );
        for (query, expected) in [
            (ExecutionWord::small(4095).unwrap(), Some(4095)),
            (ExecutionWord::nil(), Some(4098)),
            (ExecutionWord::atom(later.index()).unwrap(), None),
            (ExecutionWord::atom(earlier.index()).unwrap(), None),
            (ExecutionWord::small(5000).unwrap(), None),
        ] {
            let mut work = 0;
            assert_eq!(
                find_flat_lookup_immediate_key(
                    &owner,
                    &source,
                    external_word(1),
                    query,
                    64,
                    &mut work
                )
                .unwrap(),
                expected
            );
            assert!(work <= 13, "bounded binary probes: {work}");
        }
        for budget in [0, 1, 3] {
            let mut work = 0;
            assert_eq!(
                find_flat_lookup_immediate_key(
                    &owner,
                    &source,
                    external_word(1),
                    ExecutionWord::small(4095).unwrap(),
                    budget,
                    &mut work
                )
                .unwrap(),
                None
            );
            assert_eq!(work, budget);
        }
        let mut work = 0;
        assert_eq!(
            find_flat_lookup_immediate_key(
                &owner,
                &source,
                external_word(3),
                ExecutionWord::small(0).unwrap(),
                64,
                &mut work
            )
            .unwrap(),
            None,
            "a boxed numeric midpoint retains the original exact query"
        );
        assert_eq!(work, 1);
        let mut work = 0;
        assert_eq!(
            find_flat_lookup_immediate_key(
                &owner,
                &source,
                external_word(2),
                ExecutionWord::small(0).unwrap(),
                64,
                &mut work
            )
            .unwrap(),
            None,
            "a non-map descriptor cannot enter the Flat probe"
        );
        assert_eq!(work, 0);
    }
    owner.close();
}

#[test]
fn flat_snapshot_reads_direct_area_and_cold_roots_across_collection() {
    let domain = Domain::new();
    let map = EtfTerm::Map(vec![
        (EtfTerm::SmallInteger(1), EtfTerm::SmallInteger(10)),
        (EtfTerm::SmallInteger(2), EtfTerm::SmallInteger(20)),
    ]);
    let qualification = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&map)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let capability = qualification.lexical_semantic_capability();
    qualification
        .resident_literal_area()
        .expect("the map has an immutable literal area")
        .enable_admission()
        .unwrap();

    for source in ["direct", "area", "cold"] {
        let mut owner = if source == "cold" {
            RegionSetOwner::build(
                &domain.lease,
                FreshB5Input {
                    young: FreshDirectInput::empty(),
                    old: FreshDirectInput::empty(),
                    resident_descriptors: vec![Some(ResidentDescriptorInput::FlatMap(
                        ResidentFlatMapDescriptor::new(
                            2,
                            FlatMapPhysicalOrder::CanonicalAtBuild,
                            vec![
                                ExecutionWord::small(1).unwrap(),
                                ExecutionWord::small(10).unwrap(),
                                ExecutionWord::small(2).unwrap(),
                                ExecutionWord::small(20).unwrap(),
                            ]
                            .into_boxed_slice(),
                        )
                        .unwrap(),
                    ))]
                    .into_boxed_slice(),
                    hamt_descriptors: Box::new([]),
                    descriptor_capacity: 1,
                },
            )
            .unwrap()
        } else {
            RegionSetOwner::build_empty(&domain.lease).unwrap()
        };
        let mut root = match source {
            "direct" => {
                let mut roots = Vec::new();
                let index = append_canonical_direct_map(
                    &mut owner,
                    &domain,
                    &mut roots,
                    &[(1, 10), (2, 20)],
                );
                roots[index]
            }
            "area" => {
                owner
                    .install_prepared_same_vm_module_literal_batch(
                        &domain.lease,
                        Box::new([]),
                        prepare_module_literal_batch(&qualification, &[0], &domain.lease),
                        RegionSetFragmentInstallVHeapBase::default(),
                    )
                    .unwrap()
                    .exported_roots[0]
            }
            "cold" => external_word(1),
            _ => unreachable!(),
        };
        for order in [
            PreparedResidentMapSnapshotOrder::Representation,
            PreparedResidentMapSnapshotOrder::ExactKey,
        ] {
            for direction in [
                RegionSetPersistentMapSnapshotDirection::Forward,
                RegionSetPersistentMapSnapshotDirection::Reverse,
            ] {
                for role in [
                    RegionSetPersistentMapSnapshotRole::Association,
                    RegionSetPersistentMapSnapshotRole::Key,
                    RegionSetPersistentMapSnapshotRole::Value,
                ] {
                    let mut roots = vec![root];
                    let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
                    let mut rejected_bind = true;
                    let mut collected_pending_need = true;
                    for position in 0..2 {
                        let PreparedResidentMapSnapshotProgress::Ready {
                            entry, has_more, ..
                        } = finish_resident_snapshot_entry_for_test(
                            &mut owner,
                            &domain.lease,
                            &capability,
                            300,
                            &mut workspace,
                            &mut roots,
                            position,
                            direction,
                            role,
                            order,
                            &mut rejected_bind,
                            &mut collected_pending_need,
                        )
                        else {
                            panic!("{source} flat snapshot should select a pair");
                        };
                        assert_eq!(has_more, position == 0);
                        assert_eq!(entry.base_checkpoint(), None);
                        let selected = match direction {
                            RegionSetPersistentMapSnapshotDirection::Forward => position,
                            RegionSetPersistentMapSnapshotDirection::Reverse => 1 - position,
                        };
                        if let Some(key_role) = entry.key_role() {
                            assert_eq!(
                                roots[key_role].decode().unwrap(),
                                DecodedExecutionWord::Small(selected as i64 + 1),
                            );
                        }
                        if let Some(value_role) = entry.value_role() {
                            assert_eq!(
                                roots[value_role].decode().unwrap(),
                                DecodedExecutionWord::Small((selected as i64 + 1) * 10),
                            );
                        }
                        if position == 0 {
                            owner
                                .compact_stopped_roots(
                                    &domain.lease,
                                    RegionSetCollectionKind::Full,
                                    &mut roots,
                                )
                                .unwrap();
                            owner
                                .refresh_lexical_map_update_candidate_semantics_after_collection(
                                    &domain.lease,
                                    &capability,
                                    300,
                                    &mut workspace,
                                    &roots,
                                    &[],
                                )
                                .unwrap();
                        }
                    }
                    assert!(matches!(
                        owner
                            .start_or_resume_resident_map_snapshot(
                                &domain.lease,
                                300,
                                &mut workspace,
                                PreparedMapUpdateResidentRootSet::new(&roots, &[]),
                                &capability,
                                0,
                                2,
                                direction,
                                role,
                                order,
                                1,
                            )
                            .unwrap(),
                        PreparedResidentMapSnapshotProgress::End { work_charged: 0 }
                    ));
                    root = roots[0];
                    workspace.clear();
                    assert!(workspace.is_clear());
                }
            }
        }
        owner.close();
    }
}

fn assert_direct_hamt_iteration_routes(
    owner: &mut RegionSetOwner,
    domain: &Domain,
    capability: &crate::ActivatedModuleLiteralSemanticCapability<'_>,
    root: &mut ExecutionWord,
    generation: u64,
) {
    for reverse in [false, true] {
        let mut roots = vec![*root];
        let expected = resident_map_pairs(owner, roots[0]);
        for (key, value) in expected {
            roots.extend([key, value]);
        }
        let pair_count = (roots.len() - 1) / 2;
        let retained_count = roots.len();
        let mut path = [0; 2];
        let mut visited = 0;
        let mut collected = false;
        loop {
            let run = owner
                .with_owner_term_ref(roots[0], |term| {
                    let PreparedResidentMapIterationSelection::Run(run) =
                        term.prepare_map_iteration_run(path, reverse).unwrap()
                    else {
                        panic!("an actual Direct/Area HAMT selects stored topology");
                    };
                    run
                })
                .unwrap();
            assert_eq!(run.overlay_len(), 0);
            assert_eq!(run.stored_hash(), None);
            assert_eq!(run.member(), 0);
            for ordinal in 0..run.base_len() {
                let member = if reverse {
                    run.base_len() - ordinal - 1
                } else {
                    ordinal
                };
                let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
                assert_eq!(
                    workspace
                        .configure_resident_map_iteration_entry(generation, 0, &run, true, member),
                    Err(PreparedMapUpdateSemanticPlanRejection::Candidate)
                );
                assert!(workspace.is_clear());
                workspace
                    .configure_resident_map_iteration_entry(generation, 0, &run, false, member)
                    .unwrap();
                let mut rejected_bind = false;
                let PreparedResidentMapSnapshotProgress::Ready {
                    entry, has_more, ..
                } = finish_resident_snapshot_entry_for_test(
                    owner,
                    &domain.lease,
                    capability,
                    generation,
                    &mut workspace,
                    &mut roots,
                    0,
                    RegionSetPersistentMapSnapshotDirection::Forward,
                    RegionSetPersistentMapSnapshotRole::Association,
                    PreparedResidentMapSnapshotOrder::Representation,
                    &mut rejected_bind,
                    &mut collected,
                )
                else {
                    panic!("the selected leaf publishes one association");
                };
                assert!(rejected_bind);
                assert!(
                    !has_more,
                    "the selected snapshot ends before another map leaf"
                );
                let position = if reverse {
                    pair_count - visited - 1
                } else {
                    visited
                };
                for (actual, expected) in [
                    (entry.key_role().unwrap(), 1 + position * 2),
                    (entry.value_role().unwrap(), 2 + position * 2),
                ] {
                    assert!(
                        owner
                            .with_owner_term_ref_pair(
                                roots[actual],
                                roots[expected],
                                |actual, expected| actual.exact_equal(&expected).unwrap()
                            )
                            .unwrap()
                    );
                }
                assert!(matches!(
                    owner
                        .start_or_resume_resident_map_snapshot(
                            &domain.lease,
                            generation,
                            &mut workspace,
                            PreparedMapUpdateResidentRootSet::new(&roots, &[]),
                            capability,
                            0,
                            1,
                            RegionSetPersistentMapSnapshotDirection::Forward,
                            RegionSetPersistentMapSnapshotRole::Association,
                            PreparedResidentMapSnapshotOrder::Representation,
                            1,
                        )
                        .unwrap(),
                    PreparedResidentMapSnapshotProgress::End { work_charged: 0 }
                ));
                workspace.clear();
                roots.truncate(retained_count);
                visited += 1;
            }
            let Some(next) = run.next_path() else {
                break;
            };
            assert_ne!(next, path);
            path = next;
        }
        assert_eq!(visited, pair_count);
        assert!(
            collected,
            "a selected leaf survives Full collection before fulfillment"
        );
        *root = roots[0];
    }
}

#[test]
fn direct_hamt_packed_paths_validate_ranks_and_collision_members() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput {
                words: Box::new([]),
                starts: Box::new([]),
                capacity: 4096,
            },
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 0,
        },
    )
    .unwrap();
    let mut roots = vec![ExecutionWord::nil()];
    let mut pairs = Vec::new();
    for key in 0..33 {
        pairs.push((roots.len(), roots.len() + 1));
        roots.extend([
            ExecutionWord::small(key).unwrap(),
            ExecutionWord::small(key + 1000).unwrap(),
        ]);
    }
    // This unit input fixes route geometry independently of semantic hashing.
    // map_large_iteration:iterator_binary_pair/0 checks complete real iterator
    // outputs using the collision pinned by the retained-binary-pair hash test.
    // real_map_iterator_binary_collision_* adds live GC and refusal coverage.
    // This unit law checks packed ranks and members, not BIF batch quotas.
    let hashes = vec![0x1234_5678_9abc_def0; pairs.len()];
    let identity = owner.root_scan_identity(&domain.lease).unwrap();
    let RegionSetMapUpdatePointCommit::Changed {
        rewritten_existing_roots,
        ..
    } = owner
        .install_ordered_hamt_map(
            &domain.lease,
            roots.into_boxed_slice(),
            0,
            &pairs,
            &hashes,
            false,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap()
        .expect("the prepared vacant tail fits without complete inventory")
    else {
        panic!("fresh direct map");
    };
    assert!(
        owner
            .root_scan_identity(&domain.lease)
            .unwrap()
            .same_publication(&identity)
    );
    owner
        .with_owner_term_ref(rewritten_existing_roots[0], |term| {
            for reverse in [false, true] {
                for member in [0, 1, 15] {
                    let PreparedResidentMapIterationSelection::Run(run) = term
                        .prepare_map_iteration_run([0, member], reverse)
                        .unwrap()
                    else {
                        panic!("the member names the collision terminal");
                    };
                    assert_eq!(run.base_len(), 33);
                    assert_eq!(run.member(), member as usize);
                    assert_eq!(run.next_path(), None);
                }
                assert!(matches!(
                    term.prepare_map_iteration_run([1, 0], reverse).unwrap(),
                    PreparedResidentMapIterationSelection::InvalidPath
                ));
                assert!(matches!(
                    term.prepare_map_iteration_run([1_u64 << 60, 0], reverse)
                        .unwrap(),
                    PreparedResidentMapIterationSelection::InvalidPath
                ));
            }
        })
        .unwrap();
    owner.close();
}

#[test]
fn ordered_hamt_bulk_build_keeps_local_refusal_and_complete_growth_atomic() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let mut roots = vec![ExecutionWord::nil()];
    let mut hashes = Vec::new();
    let mut pairs = Vec::new();
    for key in 0..65 {
        let word = ExecutionWord::small(key).unwrap();
        pairs.push((roots.len(), roots.len() + 1));
        roots.extend([word, ExecutionWord::small(key + 1000).unwrap()]);
        hashes.push(rooted_hash_for_detach_test(&owner, &domain, word));
    }
    let identity = owner.root_scan_identity(&domain.lease).unwrap();
    assert!(
        owner
            .install_ordered_hamt_map(
                &domain.lease,
                roots.clone().into_boxed_slice(),
                0,
                &pairs,
                &hashes,
                false,
                RegionSetFragmentInstallVHeapBase::default()
            )
            .unwrap()
            .is_none()
    );
    assert!(
        owner
            .root_scan_identity(&domain.lease)
            .unwrap()
            .same_publication(&identity)
    );
    assert_eq!(roots[0], ExecutionWord::nil());
    let RegionSetMapUpdatePointCommit::Changed {
        rewritten_existing_roots,
        result_root_ordinal,
        allocation_words,
        ..
    } = owner
        .install_ordered_hamt_map(
            &domain.lease,
            roots.into_boxed_slice(),
            0,
            &pairs,
            &hashes,
            true,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap()
        .unwrap()
    else {
        panic!("the complete inventory builds the map");
    };
    assert_eq!(result_root_ordinal, 0);
    assert!(allocation_words > 0);
    roots = rewritten_existing_roots.into_vec();
    let old_map = roots[0];
    assert_eq!(
        owner
            .map_update_source_kind(&domain.lease, old_map)
            .unwrap(),
        PreparedMapUpdateSourceKind::DirectHamt
    );
    owner
        .with_owner_term_ref(old_map, |term| {
            let PreparedResidentMapIterationSelection::Run(run) = term
                .prepare_map_iteration_run([0, u64::MAX], false)
                .unwrap()
            else {
                panic!("ordinary leaf ignores the unused high path digit");
            };
            assert_eq!(run.base_len(), 1);
            assert_eq!(run.member(), 0);
        })
        .unwrap();
    let actual = resident_map_pairs(&owner, old_map);
    assert_eq!(actual.len(), pairs.len());
    for (key, value) in actual {
        let DecodedExecutionWord::Small(key) = key.decode().unwrap() else {
            panic!("small fixture key");
        };
        assert_eq!(
            value.decode().unwrap(),
            DecodedExecutionWord::Small(key + 1000)
        );
    }
    roots.push(old_map);
    roots[0] = ExecutionWord::nil();
    let grown = owner
        .install_ordered_hamt_map(
            &domain.lease,
            roots.into_boxed_slice(),
            0,
            &pairs,
            &hashes,
            true,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap()
        .unwrap();
    let RegionSetMapUpdatePointCommit::Changed {
        rewritten_existing_roots,
        ..
    } = grown
    else {
        panic!("the second map builds under complete roots");
    };
    let roots = rewritten_existing_roots;
    assert_ne!(roots[0], roots[roots.len() - 1]);
    assert!(
        owner
            .with_owner_term_ref_pair(roots[0], roots[roots.len() - 1], |left, right| left
                .exact_equal(&right)
                .unwrap())
            .unwrap()
    );
    owner.close();
}

#[allow(
    clippy::too_many_arguments,
    reason = "the fixture controls map source, projection, ordering, and GC expectations independently"
)]
fn assert_direct_hamt_snapshot_orders(
    owner: &mut RegionSetOwner,
    domain: &Domain,
    capability: &crate::ActivatedModuleLiteralSemanticCapability<'_>,
    root: &mut ExecutionWord,
    pair_count: usize,
    exact_pairs: &[(ExecutionWord, ExecutionWord)],
    expect_exact_key_sort_collection: bool,
    generation: u64,
) {
    assert_direct_hamt_iteration_routes(owner, domain, capability, root, generation + 10_000);
    let physical_pairs = resident_map_pairs(owner, *root);
    assert_eq!(physical_pairs.len(), pair_count);
    assert_eq!(exact_pairs.len(), pair_count);

    for order in [
        PreparedResidentMapSnapshotOrder::Representation,
        PreparedResidentMapSnapshotOrder::ExactKey,
    ] {
        for direction in [
            RegionSetPersistentMapSnapshotDirection::Forward,
            RegionSetPersistentMapSnapshotDirection::Reverse,
        ] {
            for role in [
                RegionSetPersistentMapSnapshotRole::Association,
                RegionSetPersistentMapSnapshotRole::Key,
                RegionSetPersistentMapSnapshotRole::Value,
            ] {
                let mut roots = vec![*root];
                let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
                let mut rejected_bind = false;
                let mut collected_pending_need = false;
                for position in 0..pair_count {
                    let PreparedResidentMapSnapshotProgress::Ready {
                        entry, has_more, ..
                    } = finish_resident_snapshot_entry_for_test(
                        owner,
                        &domain.lease,
                        capability,
                        generation,
                        &mut workspace,
                        &mut roots,
                        position,
                        direction,
                        role,
                        order,
                        &mut rejected_bind,
                        &mut collected_pending_need,
                    )
                    else {
                        panic!("the Direct HAMT snapshot should select every pair");
                    };
                    assert_eq!(has_more, position + 1 < pair_count);
                    assert_eq!(entry.base_checkpoint(), None);
                    assert_eq!(
                        entry.key_role().is_some(),
                        role != RegionSetPersistentMapSnapshotRole::Value
                    );
                    assert_eq!(
                        entry.value_role().is_some(),
                        role != RegionSetPersistentMapSnapshotRole::Key
                    );

                    let selected = match direction {
                        RegionSetPersistentMapSnapshotDirection::Forward => position,
                        RegionSetPersistentMapSnapshotDirection::Reverse => {
                            pair_count - position - 1
                        }
                    };
                    let (expected_key, expected_value) = match order {
                        PreparedResidentMapSnapshotOrder::Representation => {
                            let pair = physical_pairs[selected];
                            (pair.0.decode().unwrap(), pair.1.decode().unwrap())
                        }
                        PreparedResidentMapSnapshotOrder::ExactKey => {
                            let pair = exact_pairs[selected];
                            (pair.0.decode().unwrap(), pair.1.decode().unwrap())
                        }
                    };
                    if let Some(key_role) = entry.key_role() {
                        assert_eq!(roots[key_role].decode().unwrap(), expected_key);
                    }
                    if let Some(value_role) = entry.value_role() {
                        assert_eq!(roots[value_role].decode().unwrap(), expected_value);
                    }

                    if position == 0
                        && !matches!(
                            workspace
                                .direct_snapshots_for_test()
                                .last()
                                .map(|snapshot| snapshot.order),
                            Some(PreparedResidentMapSnapshotOrder::ExactKey)
                        )
                    {
                        owner
                            .compact_stopped_roots(
                                &domain.lease,
                                RegionSetCollectionKind::Full,
                                &mut roots,
                            )
                            .unwrap();
                        owner
                            .refresh_lexical_map_update_candidate_semantics_after_collection(
                                &domain.lease,
                                capability,
                                generation,
                                &mut workspace,
                                &roots,
                                &[],
                            )
                            .unwrap();
                    }
                }
                if order == PreparedResidentMapSnapshotOrder::ExactKey
                    && role == RegionSetPersistentMapSnapshotRole::Association
                {
                    let retained_roles = workspace
                        .direct_snapshots_for_test()
                        .last()
                        .map(|snapshot| {
                            snapshot
                                .entries
                                .iter()
                                .map(|entry| (entry.key_role, entry.value_role))
                                .collect::<Vec<_>>()
                        })
                        .expect("ExactKey entries retain their admitted roots");
                    assert_eq!(retained_roles.len(), pair_count);
                    assert!(
                        retained_roles.iter().all(
                            |(key_role, value_role)| key_role.is_some() && value_role.is_some()
                        )
                    );
                    for role in retained_roles
                        .iter()
                        .flat_map(|(key, value)| [*key, *value].into_iter().flatten())
                    {
                        assert!(roots.get(role).is_some());
                    }
                    owner
                        .compact_stopped_roots(
                            &domain.lease,
                            RegionSetCollectionKind::Full,
                            &mut roots,
                        )
                        .unwrap();
                    owner
                        .refresh_lexical_map_update_candidate_semantics_after_collection(
                            &domain.lease,
                            capability,
                            generation,
                            &mut workspace,
                            &roots,
                            &[],
                        )
                        .unwrap();
                    let refreshed_roles = workspace
                        .direct_snapshots_for_test()
                        .last()
                        .map(|snapshot| {
                            snapshot
                                .entries
                                .iter()
                                .map(|entry| (entry.key_role, entry.value_role))
                                .collect::<Vec<_>>()
                        })
                        .expect("collection refresh retains ExactKey entries");
                    assert_eq!(refreshed_roles, retained_roles);
                    for role in refreshed_roles
                        .iter()
                        .flat_map(|(key, value)| [*key, *value].into_iter().flatten())
                    {
                        assert!(roots.get(role).is_some());
                    }
                }
                if order != PreparedResidentMapSnapshotOrder::ExactKey
                    || expect_exact_key_sort_collection
                {
                    assert!(collected_pending_need);
                }
                assert!(rejected_bind);
                assert!(matches!(
                    owner
                        .start_or_resume_resident_map_snapshot(
                            &domain.lease,
                            generation,
                            &mut workspace,
                            PreparedMapUpdateResidentRootSet::new(&roots, &[]),
                            capability,
                            0,
                            pair_count,
                            direction,
                            role,
                            order,
                            1,
                        )
                        .unwrap(),
                    PreparedResidentMapSnapshotProgress::End {
                        work_charged: 1..=64
                    }
                ));
                *root = roots[0];
                workspace.clear();
                assert!(workspace.is_clear());
            }
        }
    }
}

#[test]
fn direct_and_nested_literal_hamt_snapshots_survive_collection() {
    let domain = Domain::new();
    let pair_counts = [33_usize, 65];
    let literals = pair_counts
        .iter()
        .map(|pair_count| {
            EtfTerm::Tuple(vec![
                EtfTerm::Integer(-1),
                EtfTerm::Map(
                    (0..*pair_count)
                        .rev()
                        .map(|key| {
                            (
                                EtfTerm::Tuple(vec![EtfTerm::SmallInteger(
                                    u8::try_from(key).unwrap(),
                                )]),
                                EtfTerm::Integer(i32::try_from(1_000 + key).unwrap()),
                            )
                        })
                        .collect(),
                ),
                EtfTerm::Integer(-2),
            ])
        })
        .collect::<Vec<_>>();
    let inputs = literals
        .iter()
        .map(ModuleLiteralInput::etf)
        .collect::<Vec<_>>();
    let qualification = domain
        .lease
        .activate_module_literal_image(&inputs, module_literal_activation_identity(), |atom| {
            Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom))
        })
        .unwrap();
    let capability = qualification.lexical_semantic_capability();
    qualification
        .resident_literal_area()
        .expect("the module owns one immutable literal area")
        .enable_admission()
        .unwrap();

    let direct_pair_count = 34;
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let bytes: Arc<[u8]> = Arc::from(vec![0_u8; 1]);
    let (mut direct_owner, mut direct_root) =
        point_validation_direct(&domain, &fragments, "small", &bytes, 1);
    let direct_exact_pairs = (0..33)
        .map(|key| (key as i64, key as i64))
        .chain([(1_000, 7)])
        .map(|(key, value)| {
            (
                ExecutionWord::small(key).unwrap(),
                ExecutionWord::small(value).unwrap(),
            )
        })
        .collect::<Vec<_>>();
    let direct_physical_pairs = resident_map_pairs(&direct_owner, direct_root);
    assert_ne!(
        direct_physical_pairs
            .iter()
            .map(|(key, _)| *key)
            .collect::<Vec<_>>(),
        direct_exact_pairs
            .iter()
            .map(|(key, _)| *key)
            .collect::<Vec<_>>(),
        "the fixture must distinguish Representation from ExactKey order",
    );
    {
        let source = LiveRegionSemanticSource::new(&direct_owner, direct_root).unwrap();
        let SemanticValue::Object(object) = source.root_value().unwrap() else {
            panic!("the promoted direct map has an object root");
        };
        assert_eq!(
            source.direct_hamt_root(object).unwrap().unwrap().1,
            direct_pair_count
        );
    }
    direct_owner
        .with_owner_term_ref(direct_root, |term| {
            assert_eq!(
                term.class().unwrap(),
                LexicalTermClass::Map {
                    pairs: direct_pair_count
                }
            );
            assert!(matches!(
                term.prepare_map_iteration_run([0; 2], false).unwrap(),
                PreparedResidentMapIterationSelection::Run(_)
            ));
        })
        .unwrap();

    // The large cursor gets a fallible active seat. A repeated capacity
    // request preserves its exact source-free receipt across collection.
    let mut admission_roots = vec![direct_root];
    let mut admission_workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
    assert_eq!(admission_workspace.map_schedules.capacity(), 0);
    assert!(matches!(
        admission_workspace.try_reserve_pending_hybrid_schedule_capacity(),
        Err(PreparedMapUpdateSemanticPlanRejection::Candidate)
    ));
    assert!(admission_workspace.is_clear());
    let request_snapshot = |owner: &mut RegionSetOwner,
                            workspace: &mut PreparedMapUpdateCandidateSemanticWorkspace,
                            roots: &mut Vec<ExecutionWord>| {
        owner
            .start_or_resume_resident_map_snapshot(
                &domain.lease,
                410,
                workspace,
                PreparedMapUpdateResidentRootSet::new(roots, &[]),
                &capability,
                0,
                0,
                RegionSetPersistentMapSnapshotDirection::Forward,
                RegionSetPersistentMapSnapshotRole::Association,
                PreparedResidentMapSnapshotOrder::Representation,
                1,
            )
            .unwrap()
    };
    assert!(matches!(
        request_snapshot(
            &mut direct_owner,
            &mut admission_workspace,
            &mut admission_roots
        ),
        PreparedResidentMapSnapshotProgress::NeedResidentIdentityCapacity { work_charged: 0 }
    ));
    admission_workspace
        .try_reserve_pending_resident_identity_capacity()
        .unwrap();
    assert!(matches!(
        request_snapshot(
            &mut direct_owner,
            &mut admission_workspace,
            &mut admission_roots
        ),
        PreparedResidentMapSnapshotProgress::NeedScheduleCapacity { work_charged: 0 }
    ));
    let pending = admission_workspace
        .pending_direct_hamt_snapshot
        .expect("the admission request retains its source coordinates");
    assert_eq!(pending.parent_role, 0);
    assert_eq!(pending.pair_count, direct_pair_count);
    assert_eq!(pending.position, 0);
    assert_eq!(
        pending.order,
        PreparedResidentMapSnapshotOrder::Representation
    );
    assert_eq!(
        pending.direction,
        RegionSetPersistentMapSnapshotDirection::Forward
    );
    assert!(matches!(
        request_snapshot(
            &mut direct_owner,
            &mut admission_workspace,
            &mut admission_roots
        ),
        PreparedResidentMapSnapshotProgress::NeedScheduleCapacity { work_charged: 0 }
    ));
    assert_eq!(
        admission_workspace.pending_direct_hamt_snapshot,
        Some(pending)
    );
    assert!(
        admission_workspace
            .direct_snapshots_for_test()
            .next()
            .is_none()
    );

    direct_owner
        .compact_stopped_roots(
            &domain.lease,
            RegionSetCollectionKind::Full,
            &mut admission_roots,
        )
        .unwrap();
    direct_owner
        .refresh_lexical_map_update_candidate_semantics_after_collection(
            &domain.lease,
            &capability,
            410,
            &mut admission_workspace,
            &admission_roots,
            &[],
        )
        .unwrap();
    assert_eq!(
        admission_workspace.pending_direct_hamt_snapshot,
        Some(pending)
    );
    assert!(matches!(
        request_snapshot(
            &mut direct_owner,
            &mut admission_workspace,
            &mut admission_roots
        ),
        PreparedResidentMapSnapshotProgress::NeedScheduleCapacity { work_charged: 0 }
    ));
    admission_workspace
        .try_reserve_pending_hybrid_schedule_capacity()
        .unwrap();
    assert!(admission_workspace.map_schedules.capacity() >= 1);
    assert_eq!(
        admission_workspace.pending_direct_hamt_snapshot,
        Some(pending)
    );
    assert!(matches!(
        admission_workspace.try_reserve_pending_hybrid_schedule_capacity(),
        Err(PreparedMapUpdateSemanticPlanRejection::Candidate)
    ));
    assert_eq!(
        admission_workspace.pending_direct_hamt_snapshot,
        Some(pending)
    );
    let admitted_capacity = admission_workspace.map_schedules.capacity();
    admission_workspace.clear();
    assert!(admission_workspace.is_clear());
    assert_eq!(
        admission_workspace.map_schedules.capacity(),
        admitted_capacity
    );
    let progress = request_snapshot(
        &mut direct_owner,
        &mut admission_workspace,
        &mut admission_roots,
    );
    assert!(!matches!(
        progress,
        PreparedResidentMapSnapshotProgress::NeedScheduleCapacity { work_charged: 0 }
    ));
    assert_eq!(admission_workspace.direct_snapshots_for_test().count(), 1);
    assert!(admission_workspace.pending_direct_hamt_snapshot.is_none());
    direct_root = admission_roots[0];
    admission_workspace.clear();

    assert_direct_hamt_snapshot_orders(
        &mut direct_owner,
        &domain,
        &capability,
        &mut direct_root,
        direct_pair_count,
        &direct_exact_pairs,
        false,
        410,
    );
    direct_owner.close();

    for (literal_index, pair_count) in pair_counts.into_iter().enumerate() {
        let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let installed = owner
            .install_prepared_same_vm_module_literal_batch(
                &domain.lease,
                Box::new([]),
                prepare_module_literal_batch(&qualification, &[literal_index], &domain.lease),
                RegionSetFragmentInstallVHeapBase::default(),
            )
            .unwrap();
        let enclosing_root = installed.exported_roots[0];
        let mut map_root = owner
            .with_owner_term_ref(enclosing_root, |term| {
                term.tuple_element_word(1).unwrap().unwrap()
            })
            .unwrap();
        let DecodedExecutionWord::External(reference) = map_root.decode().unwrap() else {
            panic!("the nested literal map retains its area coordinate");
        };
        assert!(reference.word_offset() > 0);
        {
            let source = LiveRegionSemanticSource::new(&owner, map_root).unwrap();
            let SemanticValue::Object(object) = source.root_value().unwrap() else {
                panic!("the nested literal map has an object root");
            };
            let (root, observed_count) = source.direct_hamt_root(object).unwrap().unwrap();
            assert_eq!(observed_count, pair_count);
            assert!(matches!(
                root,
                DirectHamtNodeRef::LiteralArea {
                    kind: DirectMapAllocationKind::HamtHead { map_size, .. },
                    ..
                } if map_size == pair_count
            ));
        }
        owner
            .with_owner_term_ref(map_root, |term| {
                assert_eq!(
                    term.class().unwrap(),
                    LexicalTermClass::Map { pairs: pair_count }
                );
                assert!(matches!(
                    term.prepare_map_iteration_run([0; 2], false).unwrap(),
                    PreparedResidentMapIterationSelection::Run(_)
                ));
            })
            .unwrap();
        let mut exact_pairs = resident_map_pairs(&owner, map_root);
        exact_pairs.sort_by_key(|(key, _)| {
            let mut ordinal = ExecutionWord::nil();
            assert!(
                owner
                    .project_owner_tuple_element_into(*key, 0, &mut ordinal)
                    .unwrap()
            );
            match ordinal.decode().unwrap() {
                DecodedExecutionWord::Small(value) => value,
                other => panic!("the literal key's tuple field is unexpected: {other:?}"),
            }
        });
        assert_direct_hamt_snapshot_orders(
            &mut owner,
            &domain,
            &capability,
            &mut map_root,
            pair_count,
            &exact_pairs,
            true,
            420 + literal_index as u64,
        );
        owner.close();
    }
}

#[test]
fn direct_hamt_exact_key_snapshot_schedules_nested_hamt_map_keys() {
    let domain = Domain::new();
    let nested_maps = (0..32)
        .map(|key| {
            Arc::new(
                PersistentMapStore::from_hamt_pairs_last_wins(
                    domain.vm.clone(),
                    vec![(persistent_small(key), persistent_small(key + 100))],
                )
                .unwrap(),
            )
        })
        .collect::<Vec<_>>();
    let mut resident_descriptors = Vec::with_capacity(nested_maps.len());
    let mut hamt_descriptors = Vec::with_capacity(nested_maps.len());
    for (index, map) in nested_maps.iter().enumerate() {
        let origin_key = i64::try_from(index + 1_000).unwrap();
        let origin_value = i64::try_from(index + 2_000).unwrap();
        let hash = map
            .map_update_hash_for_test(&persistent_small(origin_key))
            .unwrap();
        resident_descriptors.push(Some(ResidentDescriptorInput::MapOrigin(
            ResidentMapOriginDescriptor::new([
                ExecutionWord::small(origin_key).unwrap(),
                ExecutionWord::small(origin_value).unwrap(),
            ]),
        )));
        hamt_descriptors.push(hybrid_hamt_descriptor_for_store_origin_hash(
            Arc::clone(map),
            nested_maps.len() + index,
            u32::try_from(index + 1).unwrap(),
            hash,
        ));
    }
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: resident_descriptors.into_boxed_slice(),
            hamt_descriptors: hamt_descriptors.into_boxed_slice(),
            descriptor_capacity: nested_maps.len() * 2,
        },
    )
    .unwrap();
    let mut roots = (0..nested_maps.len())
        .map(|index| external_word(u32::try_from(nested_maps.len() + index + 1).unwrap()))
        .collect::<Vec<_>>();
    let inventory_ordinals = (0..roots.len()).collect::<Vec<_>>().into_boxed_slice();
    let plan = PreparedTermBuildPlan::build(roots.len(), |builder, inventory| {
        let mut pairs = Vec::with_capacity(32);
        for (index, _) in nested_maps.iter().enumerate() {
            let key = builder.existing(inventory.get(index).unwrap())?;
            pairs.push((key, builder.small(i64::try_from(index + 100).unwrap())?));
        }
        let map = builder.canonical_map_from_destination_ordered_roots(&pairs)?;
        builder.select_result(map)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(roots.len(), inventory_ordinals)
            .unwrap(),
    )
    .unwrap();
    let mut flat_map = owner
        .install_prepared_term_build(
            &domain.lease,
            roots.clone().into_boxed_slice(),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap();
    if let Some(rewritten) = flat_map.rewritten_existing_roots.take() {
        roots = rewritten.into_vec();
    }
    let flat_root = flat_map.exported_root;
    let flat_pairs = resident_map_pairs(&owner, flat_root);
    assert_eq!(flat_pairs.len(), 32);
    for (index, (key, _)) in flat_pairs.iter().enumerate() {
        assert_eq!(*key, roots[index]);
    }

    let hashes = flat_pairs
        .iter()
        .map(|(key, _)| rooted_hash_for_detach_test(&owner, &domain, *key))
        .collect();
    let map_role = roots.len();
    roots.push(flat_root);
    let inserted_key = ExecutionWord::small(-1).unwrap();
    let key_role = roots.len();
    roots.push(inserted_key);
    let inserted_value = ExecutionWord::small(999).unwrap();
    let value_role = roots.len();
    roots.push(inserted_value);
    let receipt = owner
        .prepare_map_update_point_receipt(
            &domain.lease,
            901,
            map_role,
            flat_root,
            key_role,
            inserted_key,
            value_role,
            inserted_value,
            rooted_hash_for_detach_test(&owner, &domain, inserted_key),
            PreparedMapUpdatePointRoute::FlatPromote {
                insertion: 0,
                pair_count: 32,
            },
        )
        .unwrap();
    let promotion = PreparedMapUpdateFlatPromotion::new(hashes, (0..=32).collect(), 32).unwrap();
    let RegionSetMapUpdatePointCommit::Changed {
        rewritten_existing_roots,
        result_root_ordinal,
        ..
    } = owner
        .install_prepared_map_update_point_with_flat_promotion(
            &domain.lease,
            901,
            roots.into_boxed_slice(),
            receipt,
            Some(promotion),
        )
        .unwrap()
    else {
        panic!("the ordered map promotes to a direct HAMT")
    };
    let direct_root = rewritten_existing_roots[result_root_ordinal];

    let qualification = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&EtfTerm::Nil)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let capability = qualification.lexical_semantic_capability();
    let mut snapshot_roots = vec![direct_root];
    let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
    let mut rejected_bind = false;
    let mut collected_pending_need = false;
    let PreparedResidentMapSnapshotProgress::Ready {
        entry, has_more, ..
    } = finish_resident_snapshot_entry_for_test(
        &mut owner,
        &domain.lease,
        &capability,
        902,
        &mut workspace,
        &mut snapshot_roots,
        0,
        RegionSetPersistentMapSnapshotDirection::Forward,
        RegionSetPersistentMapSnapshotRole::Association,
        PreparedResidentMapSnapshotOrder::ExactKey,
        &mut rejected_bind,
        &mut collected_pending_need,
    )
    else {
        panic!("the Direct ExactKey snapshot compares its nested map keys")
    };
    assert!(has_more);
    assert!(rejected_bind);
    assert_eq!(
        snapshot_roots[entry.key_role().unwrap()].decode().unwrap(),
        DecodedExecutionWord::Small(-1),
    );
    assert!(
        workspace
            .map_schedules
            .iter()
            .filter_map(PreparedMapUpdateResidentMapScheduleIn::hybrid)
            .any(|schedule| {
                matches!(
                    schedule.requester,
                    PreparedMapUpdateSemanticTaskTarget::DirectHamtOrder(_)
                )
            }),
        "comparing map-valued keys uses the nested DirectHamtOrder schedule",
    );
    workspace.clear();
    assert!(workspace.is_clear());
    owner.close();
}

#[test]
fn literal_area_flat_snapshot_separates_representation_and_exact_key_order() {
    let domain = Domain::new();
    let later_name = Atom::from_utf8(b"zz_flat_snapshot_area_atom").unwrap();
    let earlier_name = Atom::from_utf8(b"aa_flat_snapshot_area_atom").unwrap();
    let later = atom_registry::intern_atom(&later_name);
    let earlier = atom_registry::intern_atom(&earlier_name);
    assert!(later.index() < earlier.index());
    let map = EtfTerm::Map(vec![
        (EtfTerm::Atom(later_name), EtfTerm::SmallInteger(20)),
        (EtfTerm::Atom(earlier_name), EtfTerm::SmallInteger(10)),
    ]);
    let qualification = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&map)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let capability = qualification.lexical_semantic_capability();
    qualification
        .resident_literal_area()
        .expect("the map has an immutable literal area")
        .enable_admission()
        .unwrap();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let installed = owner
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([]),
            prepare_module_literal_batch(&qualification, &[0], &domain.lease),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    // The ETF keeps the authored physical order. ExactKey follows the
    // module area's qualified canonical lineage instead.
    for (order, expected) in [
        (
            PreparedResidentMapSnapshotOrder::Representation,
            [(later.index(), 20), (earlier.index(), 10)],
        ),
        (
            PreparedResidentMapSnapshotOrder::ExactKey,
            [(earlier.index(), 10), (later.index(), 20)],
        ),
    ] {
        for direction in [
            RegionSetPersistentMapSnapshotDirection::Forward,
            RegionSetPersistentMapSnapshotDirection::Reverse,
        ] {
            let mut roots = vec![installed.exported_roots[0]];
            let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
            let mut rejected_bind = true;
            let mut collected_pending_need = true;
            for position in 0..2 {
                let PreparedResidentMapSnapshotProgress::Ready {
                    entry, has_more, ..
                } = finish_resident_snapshot_entry_for_test(
                    &mut owner,
                    &domain.lease,
                    &capability,
                    301,
                    &mut workspace,
                    &mut roots,
                    position,
                    direction,
                    RegionSetPersistentMapSnapshotRole::Association,
                    order,
                    &mut rejected_bind,
                    &mut collected_pending_need,
                )
                else {
                    panic!("the literal map has a selected association");
                };
                assert_eq!(has_more, position == 0);
                let selected = match direction {
                    RegionSetPersistentMapSnapshotDirection::Forward => position,
                    RegionSetPersistentMapSnapshotDirection::Reverse => 1 - position,
                };
                let (expected_key, expected_value) = expected[selected];
                assert_eq!(
                    roots[entry.key_role().unwrap()],
                    ExecutionWord::atom(expected_key).unwrap()
                );
                assert_eq!(
                    roots[entry.value_role().unwrap()].decode().unwrap(),
                    DecodedExecutionWord::Small(expected_value)
                );
            }
            workspace.clear();
            assert!(workspace.is_clear());
        }
    }
    owner.close();
}

#[test]
fn literal_area_hamt_streams_named_fields_and_flat_copy_children() {
    let domain = Domain::new();
    let list_key = Atom::from_utf8(b"area_snapshot_list").unwrap();
    let iodata_key = Atom::from_utf8(b"area_snapshot_iodata").unwrap();
    let scalar_key = Atom::from_utf8(b"area_snapshot_scalar").unwrap();
    let mut fields = vec![
        (
            EtfTerm::Atom(list_key.clone()),
            EtfTerm::List {
                elements: vec![EtfTerm::SmallInteger(253), EtfTerm::SmallInteger(254)],
                tail: Box::new(EtfTerm::Nil),
            },
        ),
        (
            EtfTerm::Atom(iodata_key.clone()),
            EtfTerm::List {
                elements: vec![EtfTerm::SmallInteger(65), EtfTerm::SmallInteger(66)],
                tail: Box::new(EtfTerm::Nil),
            },
        ),
        (
            EtfTerm::Atom(scalar_key.clone()),
            EtfTerm::SmallInteger(253),
        ),
    ];
    for index in 0..37 {
        let name = format!("area_snapshot_padding_{index:02}");
        fields.push((
            EtfTerm::Atom(Atom::from_utf8(name.as_bytes()).unwrap()),
            EtfTerm::SmallInteger(index),
        ));
    }
    assert_eq!(fields.len(), 40);
    let expected_container = PersistentMapStore::from_hamt_pairs_last_wins(
        domain.vm.clone(),
        fields
            .iter()
            .map(|(key, _)| {
                let EtfTerm::Atom(key) = key else {
                    unreachable!("the fixture uses atom keys");
                };
                (
                    PersistentRoot::inline(PortableImmediate::atom(key.clone())),
                    persistent_small(0),
                )
            })
            .collect(),
    )
    .unwrap()
    .flat_copy_hamt_words(std::iter::empty())
    .unwrap();
    let literal = EtfTerm::Map(fields);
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
        .expect("the module image retains its immutable map area")
        .enable_admission()
        .unwrap();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let root = owner
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([]),
            prepare_module_literal_batch(&cohort, &[0], &domain.lease),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap()
        .exported_roots[0];
    {
        let source = LiveB5Source::open_region_set_detach(&owner).unwrap();
        let DecodedExecutionWord::External(reference) = root.decode().unwrap() else {
            panic!("the selected map keeps its public literal-area root");
        };
        assert!(matches!(
            LiteralAreaMapAllocationView::public_root_kind(
                &source,
                reference,
                RelocationWordLocation::Root(0),
            )
            .unwrap(),
            Some(DirectMapAllocationKind::HamtHead { map_size: 40, .. })
        ));
    }

    let copied_words = owner
        .with_owner_term_ref(root, |term| {
            assert_eq!(
                term.atom_map_scalar(&scalar_key, 40).unwrap(),
                Some((None, Some(253)))
            );
            assert_eq!(
                term.atom_map_iodata(&iodata_key).unwrap(),
                Some(vec![65, 66])
            );
            let mut observed = Vec::new();
            assert_eq!(
                term.visit_atom_map_list(&list_key, 4, |field| {
                    observed.push(field);
                    true
                })
                .unwrap(),
                Some(RegionSetListVisit::Proper { elements: 2 })
            );
            assert_eq!(
                observed,
                vec![
                    LexicalBoundedMapField::Small(253),
                    LexicalBoundedMapField::Small(254),
                ]
            );
            term.flat_copy_words().unwrap()
        })
        .unwrap();
    assert_eq!(copied_words, expected_container + 8);
    owner.close();
}

#[test]
fn direct_and_area_map_alias_queries_keep_the_original_candidate_after_collection() {
    const PAIRS: usize = 33;
    let domain = Domain::new();
    let shared_pairs = (0..PAIRS)
        .map(|key| {
            (
                EtfTerm::SmallInteger(u8::try_from(key).unwrap()),
                EtfTerm::SmallInteger(u8::try_from(key + 100).unwrap()),
            )
        })
        .collect::<Vec<_>>();
    let key_map = EtfTerm::Map(shared_pairs.clone());
    let mut outer_pairs = shared_pairs[..PAIRS - 1].to_vec();
    outer_pairs.push((key_map, EtfTerm::Integer(777)));
    // K and M have the same cardinality and a common key prefix. Comparing
    // the candidate K with query M must descend into both maps. The outer
    // membership cursor for M remains physical while M also needs key order.
    let literal = EtfTerm::Tuple(vec![EtfTerm::Integer(-1), EtfTerm::Map(outer_pairs)]);

    for area in [false, true] {
        let qualification = domain
            .lease
            .activate_module_literal_image(
                &[ModuleLiteralInput::etf(&literal)],
                module_literal_activation_identity(),
                |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
            )
            .unwrap();
        if area {
            qualification.enable_literal_area_admission_for_test();
        }
        let capability = qualification.lexical_semantic_capability();
        let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let tuple = owner
            .install_prepared_same_vm_module_literal_batch(
                &domain.lease,
                Box::new([]),
                prepare_module_literal_batch(&qualification, &[0], &domain.lease),
                RegionSetFragmentInstallVHeapBase::default(),
            )
            .unwrap()
            .exported_roots[0];
        let mut map = owner
            .with_owner_term_ref(tuple, |term| term.tuple_element_word(1).unwrap().unwrap())
            .unwrap();
        let source = LiveRegionSemanticSource::new(&owner, map).unwrap();
        let SemanticValue::Object(object) = source.root_value().unwrap() else {
            panic!("the fixture is a map")
        };
        let (root, count) = source.direct_hamt_root(object).unwrap().unwrap();
        assert_eq!(count, PAIRS);
        assert_eq!(matches!(root, DirectHamtNodeRef::LiteralArea { .. }), area);
        let pairs = resident_map_pairs(&owner, map);
        let mut key = pairs
            .iter()
            .find_map(|(key, _)| {
                owner
                    .with_owner_term_ref(*key, |term| {
                        matches!(
                            term.class().unwrap(),
                            LexicalTermClass::Map { pairs: PAIRS }
                        )
                        .then_some(*key)
                    })
                    .unwrap()
            })
            .unwrap();
        drop(source);

        let scalar_keys = pairs
            .iter()
            .filter_map(|(key, _)| match key.decode().unwrap() {
                DecodedExecutionWord::Small(value) => Some(value),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert!(
            scalar_keys.windows(2).any(|keys| keys[0] > keys[1]),
            "physical order differs from canonical key order"
        );
        for purpose in [
            PreparedLexicalSemanticPurpose::MapMembership,
            PreparedLexicalSemanticPurpose::GetMapElements,
        ] {
            let (query, expected) = if purpose == PreparedLexicalSemanticPurpose::MapMembership {
                (map, None)
            } else {
                (key, Some(777))
            };
            let mut roots = vec![map, query, key];
            let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
            let mut collected = false;
            let mut overlapping_facets = false;
            let mut retired_query_alias = false;
            let mut complete = false;
            for _ in 0..100_000 {
                let progress = owner
                    .start_or_resume_map_update_semantic_pair(
                        &domain.lease,
                        1_403,
                        &mut workspace,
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
                if let Some(prefix) = workspace.routed_lookup_retained_root_prefix() {
                    assert_eq!(
                        prefix, 3,
                        "only admitted hash/comparison descendants retire"
                    );
                    roots.truncate(prefix);
                }
                let both = workspace
                    .map_schedules
                    .iter()
                    .filter_map(PreparedMapUpdateResidentMapScheduleIn::direct)
                    .any(|schedule| {
                        schedule.parent_role == 0
                            && schedule.physical.is_some()
                            && schedule.canonical.is_some()
                    });
                overlapping_facets |= both;
                if !collected && (both || expected.is_some()) && matches!(progress,
                    PreparedMapUpdateCandidateSemanticProgress::Pending { .. }
                        | PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRoot { .. }) {
                    owner.compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Full, &mut roots).unwrap();
                    owner.refresh_lexical_map_update_candidate_semantics_after_collection(
                        &domain.lease, &capability, 1_403, &mut workspace, &roots, &[],
                    ).unwrap();
                    collected = true;
                }
                match progress {
                    PreparedMapUpdateCandidateSemanticProgress::Pending { .. } => {}
                    PreparedMapUpdateCandidateSemanticProgress::NeedPairCapacity { .. } => {
                        workspace.try_reserve_pending_pair_capacity().unwrap()
                    }
                    PreparedMapUpdateCandidateSemanticProgress::NeedHashCapacity { .. } => {
                        workspace.try_reserve_pending_hash_capacity().unwrap()
                    }
                    PreparedMapUpdateCandidateSemanticProgress::NeedBindingCapacity { .. } => {
                        workspace.try_reserve_pending_binding_capacity().unwrap()
                    }
                    PreparedMapUpdateCandidateSemanticProgress::NeedResidentIdentityCapacity {
                        ..
                    } => workspace
                        .try_reserve_pending_resident_identity_capacity()
                        .unwrap(),
                    PreparedMapUpdateCandidateSemanticProgress::NeedHybridScheduleCapacity {
                        ..
                    } => {
                        let unchanged = owner_projection_state(&owner);
                        let repeated = owner
                            .start_or_resume_map_update_semantic_pair(
                                &domain.lease,
                                1_403,
                                &mut workspace,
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
                        assert!(matches!(repeated, PreparedMapUpdateCandidateSemanticProgress::NeedHybridScheduleCapacity { .. }));
                        assert_eq!(owner_projection_state(&owner), unchanged);
                        workspace
                            .try_reserve_pending_hybrid_schedule_capacity()
                            .unwrap();
                    }
                    PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRoot {
                        need,
                        ..
                    } => {
                        let mut child = ExecutionWord::nil();
                        owner
                            .fulfill_map_update_resident_semantic_root(
                                &domain.lease,
                                roots[need.source_role()],
                                1_403,
                                need.source_role(),
                                &need,
                                &mut child,
                            )
                            .unwrap();
                        let role = roots.len();
                        roots.push(child);
                        workspace.bind_resident_semantic_root(&need, role).unwrap();
                    }
                    PreparedMapUpdateCandidateSemanticProgress::RetireDuplicateResidentRoot {
                        duplicate_role,
                        canonical_role,
                        ..
                    } => {
                        retired_query_alias |= canonical_role == 1;
                        assert_eq!(duplicate_role + 1, roots.len());
                        roots.pop();
                    }
                    PreparedMapUpdateCandidateSemanticProgress::ReadyMembership {
                        selected: None,
                        ..
                    } if purpose == PreparedLexicalSemanticPurpose::MapMembership => {
                        assert!(expected.is_none());
                        complete = true;
                        break;
                    }
                    PreparedMapUpdateCandidateSemanticProgress::ReadyRoutedMembership {
                        found,
                        ..
                    } if purpose == PreparedLexicalSemanticPurpose::GetMapElements => {
                        assert_eq!(found, expected.is_some());
                        if let Some(value) = expected {
                            let selection = owner
                                .finish_map_update_get_map_elements_selection(
                                    &domain.lease,
                                    1_403,
                                    &mut workspace,
                                    PreparedMapUpdateResidentRootSet::new(&roots, &[]),
                                    &capability,
                                    PreparedLexicalSemanticOperandRef::Resident(roots[0]),
                                    Some(0),
                                    None,
                                )
                                .unwrap();
                            let Ok(Ok(words)) = owner
                                .try_install_resident_get_map_elements_selection(
                                    &domain.lease,
                                    selection,
                                )
                            else {
                                panic!("the selected value installs under its original owner")
                            };
                            assert_eq!(words.as_ref(), &[ExecutionWord::small(value).unwrap()]);
                        }
                        complete = true;
                        break;
                    }
                    other => panic!("map alias query returned {other:?}"),
                }
            }
            assert!(complete, "the original bounded query terminates");
            assert!(collected, "the actual query crosses a collection");
            if expected.is_none() {
                assert!(
                    overlapping_facets,
                    "M is both an outer physical cursor and a nested canonical operand"
                );
            }
            if purpose == PreparedLexicalSemanticPurpose::GetMapElements {
                assert!(
                    retired_query_alias,
                    "the candidate reuses the original query-key role"
                );
            }
            map = roots[0];
            key = roots[2];
            workspace.clear();
            assert!(workspace.is_clear());
        }
        owner.close();
    }
}

// A scalar query has the same work bound for a small or large source. Its
// actual last physical key makes a sequential fallback fail this law.
#[test]
fn direct_and_area_get_map_elements_routes_only_the_requested_key() {
    for area in [false, true] {
        for size in [33, 4096] {
            let domain = Domain::new();
            let pairs = (1..=size)
                .map(|key| (EtfTerm::Integer(key), EtfTerm::Integer(key + 10_000)))
                .collect();
            let literal = EtfTerm::Tuple(vec![EtfTerm::Integer(-1), EtfTerm::Map(pairs)]);
            let qualification = domain
                .lease
                .activate_module_literal_image(
                    &[ModuleLiteralInput::etf(&literal)],
                    module_literal_activation_identity(),
                    |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
                )
                .unwrap();
            if area {
                qualification.enable_literal_area_admission_for_test();
            }
            let capability = qualification.lexical_semantic_capability();
            let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
            let tuple = owner
                .install_prepared_same_vm_module_literal_batch(
                    &domain.lease,
                    Box::new([]),
                    prepare_module_literal_batch(&qualification, &[0], &domain.lease),
                    RegionSetFragmentInstallVHeapBase::default(),
                )
                .unwrap()
                .exported_roots[0];
            let mut map = owner
                .with_owner_term_ref(tuple, |term| term.tuple_element_word(1).unwrap().unwrap())
                .unwrap();
            if area {
                let DecodedExecutionWord::External(reference) = map.decode().unwrap() else {
                    panic!("the original map retains its literal-area source");
                };
                assert!(reference.word_offset() > 0);
            }
            assert_eq!(
                owner.map_update_source_kind(&domain.lease, map).unwrap(),
                PreparedMapUpdateSourceKind::DirectHamt
            );
            let key = resident_map_pairs(&owner, map).last().unwrap().0;
            let DecodedExecutionWord::Small(key_number) = key.decode().unwrap() else {
                panic!("the actual map has integer keys");
            };
            let found = finish_direct_routed_value_for_test(
                &mut owner,
                &domain,
                &capability,
                &mut map,
                PreparedLexicalSemanticOperandRef::Resident(key),
                false,
            );
            assert_eq!(
                found.value,
                Some(ExecutionWord::small(key_number + 10_000).unwrap())
            );
            assert!(
                found.work <= 128,
                "point selection cannot scan the map: {}",
                found.work
            );
            assert!(
                !found.refused,
                "an immediate key needs no descendant admission"
            );
            let missing = finish_direct_routed_value_for_test(
                &mut owner,
                &domain,
                &capability,
                &mut map,
                PreparedLexicalSemanticOperandRef::Resident(ExecutionWord::small(-999).unwrap()),
                false,
            );
            assert_eq!(missing.value, None);
            assert!(
                missing.work <= 128,
                "a missing point cannot scan the map: {}",
                missing.work
            );
            assert_eq!(resident_map_pairs(&owner, map).len(), size as usize);
            owner.close();
        }
    }
}

#[test]
fn direct_and_area_routed_collision_keys_retry_and_collect_exactly() {
    // Each second word inverts the current routing mix after the first
    // word, producing distinct complete hash collisions without a hash hook.
    let collisions = [
        (0_u64, 0_u64),
        (1, 13273473002673812088),
        (2, 6749343866351747214),
        (3, 371743567440782575),
        (4, 6791781362157196554),
    ]
    .map(|(first, second)| {
        let mut bytes = first.to_be_bytes().to_vec();
        bytes.extend_from_slice(&second.to_be_bytes());
        bytes
    });
    for area in [false, true] {
        for query_area in [false, true] {
            let domain = Domain::new();
            let mut pairs = (0..33)
                .map(|key| (EtfTerm::Integer(key), EtfTerm::Integer(key)))
                .collect::<Vec<_>>();
            pairs.extend(collisions[..4].iter().enumerate().map(|(index, bytes)| {
                (
                    EtfTerm::Binary(bytes.clone()),
                    EtfTerm::Integer(111 * (i32::try_from(index).unwrap() + 1)),
                )
            }));
            let literal = EtfTerm::Tuple(vec![EtfTerm::Integer(-1), EtfTerm::Map(pairs)]);
            let qualification = domain
                .lease
                .activate_module_literal_image(
                    &[ModuleLiteralInput::etf(&literal)],
                    module_literal_activation_identity(),
                    |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
                )
                .unwrap();
            if area {
                qualification.enable_literal_area_admission_for_test();
            }
            let capability = qualification.lexical_semantic_capability();
            let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
            let tuple = owner
                .install_prepared_same_vm_module_literal_batch(
                    &domain.lease,
                    Box::new([]),
                    prepare_module_literal_batch(&qualification, &[0], &domain.lease),
                    RegionSetFragmentInstallVHeapBase::default(),
                )
                .unwrap()
                .exported_roots[0];
            let mut map = owner
                .with_owner_term_ref(tuple, |term| term.tuple_element_word(1).unwrap().unwrap())
                .unwrap();
            // The query is equal to the last collision member but comes from
            // a separate source, including a different Area in the Area pair.
            let query_literal = EtfTerm::Tuple(vec![
                EtfTerm::Integer(-1),
                EtfTerm::Binary(collisions[3].clone()),
            ]);
            let query_qualification = domain
                .lease
                .activate_module_literal_image(
                    &[ModuleLiteralInput::etf(&query_literal)],
                    module_literal_activation_identity(),
                    |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
                )
                .unwrap();
            if query_area {
                query_qualification.enable_literal_area_admission_for_test();
            }
            let query = owner
                .install_prepared_same_vm_module_literal_batch(
                    &domain.lease,
                    Box::new([map]),
                    prepare_module_literal_batch(&query_qualification, &[0], &domain.lease),
                    RegionSetFragmentInstallVHeapBase::default(),
                )
                .unwrap();
            if let Some(roots) = query.rewritten_existing_roots {
                map = roots[0];
            }
            let key = owner
                .with_owner_term_ref(query.exported_roots[0], |term| {
                    term.tuple_element_word(1).unwrap().unwrap()
                })
                .unwrap();
            if area && query_area {
                let DecodedExecutionWord::External(map_ref) = map.decode().unwrap() else {
                    panic!("the original map retains its Area");
                };
                let DecodedExecutionWord::External(key_ref) = key.decode().unwrap() else {
                    panic!("the original key retains its independent Area");
                };
                let source = LiveB5Source::open_region_set_detach(&owner).unwrap();
                let (_, map_area) = source
                    .literal_area_binding(map_ref, RelocationWordLocation::Root(0))
                    .unwrap();
                let (_, key_area) = source
                    .literal_area_binding(key_ref, RelocationWordLocation::Root(1))
                    .unwrap();
                assert!(!map_area.same_source(key_area));
            }
            let pairs = resident_map_pairs(&owner, map);
            let collision_keys = pairs
                .iter()
                .filter_map(|(key, _)| {
                    owner
                        .with_owner_term_ref(*key, |term| {
                            matches!(term.class().unwrap(), LexicalTermClass::Binary { .. })
                                .then_some(*key)
                        })
                        .unwrap()
                })
                .collect::<Vec<_>>();
            assert_eq!(collision_keys.len(), 4);
            let hashes = collision_keys
                .iter()
                .map(|key| {
                    owner
                        .with_owner_term_ref(*key, |term| term.exact_hash().unwrap())
                        .unwrap()
                })
                .collect::<Vec<_>>();
            assert!(
                hashes.iter().all(|hash| *hash == hashes[0]),
                "the original keys share an exact hash"
            );
            let found = finish_direct_routed_value_for_test(
                &mut owner,
                &domain,
                &capability,
                &mut map,
                PreparedLexicalSemanticOperandRef::Resident(key),
                true,
            );
            assert_eq!(found.value, Some(ExecutionWord::small(444).unwrap()));
            assert_eq!(
                found.matched_candidate,
                Some(3),
                "unequal collision members cannot restart the query"
            );
            assert!(
                found.refused,
                "the original pending candidate survives admission refusal"
            );
            assert_eq!(resident_map_pairs(&owner, map).len(), 37);
            if !query_area {
                let activated = domain
                    .lease
                    .activate_module_literal_image(
                        &[ModuleLiteralInput::etf(&EtfTerm::Binary(
                            collisions[3].clone(),
                        ))],
                        module_literal_activation_identity(),
                        |atom| {
                            Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom))
                        },
                    )
                    .unwrap();
                let operand = activated.select_role(&activated.roles()[0]).unwrap();
                let found = operand
                    .with_term_ref(|key| {
                        finish_direct_routed_value_for_test(
                            &mut owner,
                            &domain,
                            &activated.lexical_semantic_capability(),
                            &mut map,
                            PreparedLexicalSemanticOperandRef::Activated(&key),
                            true,
                        )
                    })
                    .unwrap();
                assert_eq!(found.value, Some(ExecutionWord::small(444).unwrap()));
                assert_eq!(found.matched_candidate, Some(3));
                assert!(found.refused);
            }
            if !query_area {
                let absent = domain
                    .lease
                    .activate_module_literal_image(
                        &[ModuleLiteralInput::etf(&EtfTerm::Binary(
                            collisions[4].clone(),
                        ))],
                        module_literal_activation_identity(),
                        |atom| {
                            Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom))
                        },
                    )
                    .unwrap();
                let operand = absent.select_role(&absent.roles()[0]).unwrap();
                let missing = operand
                    .with_term_ref(|key| {
                        finish_direct_routed_value_for_test(
                            &mut owner,
                            &domain,
                            &absent.lexical_semantic_capability(),
                            &mut map,
                            PreparedLexicalSemanticOperandRef::Activated(&key),
                            true,
                        )
                    })
                    .unwrap();
                assert_eq!(missing.value, None);
                assert!(missing.refused);
            }
            owner.close();
        }
    }
}

#[test]
fn direct_and_area_routed_value_reprojects_the_selected_boxed_child() {
    for area in [false, true] {
        let domain = Domain::new();
        let pairs = (0..33)
            .map(|key| {
                (
                    EtfTerm::Integer(key),
                    EtfTerm::Tuple(vec![EtfTerm::Integer(key + 100)]),
                )
            })
            .collect();
        let literal = EtfTerm::Tuple(vec![EtfTerm::Integer(-1), EtfTerm::Map(pairs)]);
        let qualification = domain
            .lease
            .activate_module_literal_image(
                &[ModuleLiteralInput::etf(&literal)],
                module_literal_activation_identity(),
                |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
            )
            .unwrap();
        if area {
            qualification.enable_literal_area_admission_for_test();
        }
        let capability = qualification.lexical_semantic_capability();
        let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let tuple = owner
            .install_prepared_same_vm_module_literal_batch(
                &domain.lease,
                Box::new([]),
                prepare_module_literal_batch(&qualification, &[0], &domain.lease),
                RegionSetFragmentInstallVHeapBase::default(),
            )
            .unwrap()
            .exported_roots[0];
        let mut map = owner
            .with_owner_term_ref(tuple, |term| term.tuple_element_word(1).unwrap().unwrap())
            .unwrap();
        let found = finish_direct_routed_value_for_test(
            &mut owner,
            &domain,
            &capability,
            &mut map,
            PreparedLexicalSemanticOperandRef::Resident(ExecutionWord::small(32).unwrap()),
            false,
        );
        let value = found
            .value
            .expect("the original boxed value remains present");
        let expected = resident_map_pairs(&owner, map)
            .into_iter()
            .find(|(key, _)| *key == ExecutionWord::small(32).unwrap())
            .unwrap()
            .1;
        assert_eq!(
            value, expected,
            "selection retains the original value identity"
        );
        assert_eq!(
            owner
                .with_owner_term_ref(value, |term| {
                    term.tuple_element_word(0).unwrap().unwrap()
                })
                .unwrap(),
            ExecutionWord::small(132).unwrap()
        );
        if area {
            let DecodedExecutionWord::External(reference) = value.decode().unwrap() else {
                panic!("the original boxed value keeps its Area source");
            };
            LiveB5Source::open_region_set_detach(&owner)
                .unwrap()
                .literal_area_binding(reference, RelocationWordLocation::Root(0))
                .unwrap();
        }
        owner.close();
    }
}

struct DirectRoutedValueForTest {
    value: Option<ExecutionWord>,
    work: usize,
    refused: bool,
    matched_candidate: Option<usize>,
}

fn finish_direct_routed_value_for_test(
    owner: &mut RegionSetOwner,
    domain: &Domain,
    capability: &crate::ActivatedModuleLiteralSemanticCapability<'_>,
    map: &mut ExecutionWord,
    key: PreparedLexicalSemanticOperandRef<'_>,
    refuse_candidate_once: bool,
) -> DirectRoutedValueForTest {
    const GENERATION: u64 = 1_741;
    let resident_key = match key {
        PreparedLexicalSemanticOperandRef::Resident(word) => word,
        PreparedLexicalSemanticOperandRef::Activated(_) => ExecutionWord::nil(),
    };
    let mut seeds = [*map, resident_key];
    let mut semantic_roots = Vec::new();
    let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
    let mut work = 0_usize;
    let mut refused = false;
    let mut collected_pending = false;
    let mut found = None;
    let mut matched_candidate = None;
    for _ in 0..4096 {
        let mut refused_now = false;
        let refuse_this_candidate = workspace.routed_lookup.as_ref().is_some_and(|query| {
            matches!(query.stage,
                PreparedRoutedMapLookupStage::RetireRoots { candidate, .. }
                    | PreparedRoutedMapLookupStage::Collision { candidate, .. } if candidate >= 2)
        });
        let before = refuse_candidate_once.then(|| owner_projection_state(owner));
        let bank_len = semantic_roots.len();
        let (incoming, incoming_role, incoming_ordinal) = match key {
            PreparedLexicalSemanticOperandRef::Resident(_) => (
                PreparedLexicalSemanticOperandRef::Resident(seeds[1]),
                Some(1),
                None,
            ),
            PreparedLexicalSemanticOperandRef::Activated(operand) => (
                PreparedLexicalSemanticOperandRef::Activated(operand),
                None,
                Some(0),
            ),
        };
        let result = owner.with_yielding_semantic_pair_loan(|loan| {
            loan.advance_lexical_with_resident_root_bank(
                &domain.lease,
                GENERATION,
                &mut workspace,
                seeds,
                &mut semantic_roots,
                capability,
                PreparedLexicalSemanticPurpose::GetMapElements,
                PreparedLexicalSemanticOperandRef::Resident(seeds[0]),
                Some(0),
                None,
                incoming,
                incoming_role,
                incoming_ordinal,
                1,
                |_| {
                    if refuse_candidate_once && refuse_this_candidate && !refused {
                        refused = true;
                        refused_now = true;
                        false
                    } else {
                        true
                    }
                },
            )
        });
        let progress = match result {
            Ok(step) => {
                assert!(
                    step.work <= 1,
                    "each physical slice preserves its original bound"
                );
                work += step.work;
                step.progress
            }
            Err(PreparedMapUpdateCandidateSemanticRootBankFailure::Plan(
                PreparedMapUpdateSemanticPlanRejection::Allocation,
            )) if refused_now => {
                assert_eq!(owner_projection_state(owner), before.unwrap());
                assert_eq!(semantic_roots.len(), bank_len);
                assert!(matches!(
                    workspace
                        .pending_resident_root
                        .as_ref()
                        .map(|need| &need.locus),
                    Some(PreparedMapUpdateResidentSemanticRootLocus::DirectHamtCandidate { .. })
                ));
                PreparedMapUpdateCandidateSemanticProgress::Pending { work_charged: 0 }
            }
            Err(error) => panic!("the original routed point failed: {error:?}"),
        };
        assert!(
            semantic_roots.len() <= 1,
            "only the active binary candidate occupies the appended bank"
        );
        if let Some(prefix) = workspace.routed_lookup_retained_root_prefix() {
            assert_eq!(prefix, seeds.len());
            assert!(
                semantic_roots.is_empty(),
                "each completed phase retires to its input prefix"
            );
        }
        let query = workspace
            .routed_lookup
            .as_ref()
            .expect("the original query remains routed");
        assert!(matches!(
            query.source,
            PreparedRoutedMapLookupSource::Direct { .. }
        ));
        // Refusal must leave the actual pending child live across relocation.
        // Scalar controls collect at the hash-to-route handoff instead.
        if !collected_pending
            && matches!(
                query.stage,
                PreparedRoutedMapLookupStage::RetireRoots { .. }
                    | PreparedRoutedMapLookupStage::Collision { .. }
            )
            && (!refuse_candidate_once || refused)
        {
            let before = query.stage;
            let need = workspace.pending_resident_root.clone();
            let mut all_roots = seeds.to_vec();
            all_roots.extend_from_slice(&semantic_roots);
            owner
                .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Full, &mut all_roots)
                .unwrap();
            seeds.copy_from_slice(&all_roots[..2]);
            semantic_roots.copy_from_slice(&all_roots[2..]);
            owner
                .refresh_lexical_map_update_candidate_semantics_after_collection(
                    &domain.lease,
                    capability,
                    GENERATION,
                    &mut workspace,
                    &seeds,
                    &semantic_roots,
                )
                .unwrap();
            assert_eq!(before, workspace.routed_lookup.as_ref().unwrap().stage);
            if let Some(need) = need {
                assert!(workspace.expects_resident_semantic_root(&need));
            }
            collected_pending = true;
        }
        use PreparedMapUpdateCandidateSemanticProgress as Progress;
        match progress {
            Progress::Pending { .. } => {}
            Progress::NeedPairCapacity { .. } => {
                workspace.try_reserve_pending_pair_capacity().unwrap()
            }
            Progress::NeedHashCapacity { .. } => {
                workspace.try_reserve_pending_hash_capacity().unwrap()
            }
            Progress::NeedBindingCapacity { .. } => {
                workspace.try_reserve_pending_binding_capacity().unwrap()
            }
            Progress::NeedResidentIdentityCapacity { .. } => workspace
                .try_reserve_pending_resident_identity_capacity()
                .unwrap(),
            Progress::NeedHybridScheduleCapacity { .. } => workspace
                .try_reserve_pending_hybrid_schedule_capacity()
                .unwrap(),
            Progress::RetireDuplicateResidentRoot { duplicate_role, .. } => {
                assert_eq!(duplicate_role + 1, seeds.len() + semantic_roots.len());
                semantic_roots.pop();
            }
            Progress::ReadyRoutedMembership {
                found: selected, ..
            } => {
                found = Some(selected);
                if let Some(PreparedRoutedMapLookup {
                    stage: PreparedRoutedMapLookupStage::Matched { candidate, .. },
                    ..
                }) = workspace.routed_lookup.as_ref()
                {
                    matched_candidate = Some(*candidate);
                }
                break;
            }
            other => panic!("the existing root bank must contain every descendant: {other:?}"),
        }
    }
    let found = found.expect("the original routed query terminates");
    assert!(collected_pending);
    let mut all_roots = seeds.to_vec();
    all_roots.extend_from_slice(&semantic_roots);
    owner
        .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Full, &mut all_roots)
        .unwrap();
    seeds.copy_from_slice(&all_roots[..2]);
    semantic_roots.copy_from_slice(&all_roots[2..]);
    owner
        .refresh_lexical_map_update_candidate_semantics_after_collection(
            &domain.lease,
            capability,
            GENERATION,
            &mut workspace,
            &seeds,
            &semantic_roots,
        )
        .unwrap();
    *map = seeds[0];
    if !found {
        workspace.clear();
        assert!(workspace.is_clear());
        return DirectRoutedValueForTest {
            value: None,
            work,
            refused,
            matched_candidate,
        };
    }
    let selection = owner
        .finish_map_update_get_map_elements_selection(
            &domain.lease,
            GENERATION,
            &mut workspace,
            PreparedMapUpdateResidentRootSet::new(&seeds, &semantic_roots),
            capability,
            PreparedLexicalSemanticOperandRef::Resident(seeds[0]),
            Some(0),
            None,
        )
        .unwrap();
    assert!(workspace.is_clear());
    let Ok(Ok(values)) =
        owner.try_install_resident_get_map_elements_selection(&domain.lease, selection)
    else {
        panic!("the actual selected value remains under its original resident owner");
    };
    DirectRoutedValueForTest {
        value: Some(values[0]),
        work,
        refused,
        matched_candidate,
    }
}
