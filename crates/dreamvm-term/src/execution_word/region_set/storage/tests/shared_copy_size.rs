//! Unit tests for `shared_copy_words` on `RegionSetTermRef`.

use super::*;

fn build_and_measure<F>(build: F) -> (u64, u64)
where
    F: for<'a> FnOnce(&mut TermBuilder<'a>) -> Result<BuiltTerm<'a>, RegionSetTermBuildRejection>,
{
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let root = build(builder)?;
        builder.select_result(root)
    })
    .unwrap()
    .prepare_same_vm_process_term_build_with_transient_pins(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        0,
        0,
    )
    .unwrap();
    let base = RegionSetFragmentInstallVHeapBase::default();
    let root = owner
        .install_prepared_term_build(&domain.lease, Box::new([]), base, plan)
        .unwrap()
        .exported_root;
    let shared = owner
        .with_term_ref(&domain.lease, root, |term| term.shared_copy_words())
        .unwrap()
        .unwrap();
    let flat = owner
        .with_term_ref(&domain.lease, root, |term| term.flat_copy_words())
        .unwrap()
        .unwrap();
    (shared, flat)
}

#[test]
fn shared_copy_words_immediate_and_nil_occupy_zero_words() {
    let (shared, flat) = build_and_measure(|b| b.small(42));
    assert_eq!(shared, 0);
    assert_eq!(flat, 0);

    let (shared, flat) = build_and_measure(|b| b.nil());
    assert_eq!(shared, 0);
    assert_eq!(flat, 0);
}

#[test]
fn shared_copy_words_cons_and_shared_cons() {
    let (shared, flat) = build_and_measure(|b| {
        let one = b.small(1)?;
        let two = b.small(2)?;
        b.cons(one, two)
    });
    assert_eq!(shared, 2);
    assert_eq!(flat, 2);

    let (shared, flat) = build_and_measure(|b| {
        let one = b.small(1)?;
        let two = b.small(2)?;
        let c = b.cons(one, two)?;
        b.cons(c, c)
    });
    assert_eq!(shared, 4);
    assert_eq!(flat, 6);
}

#[test]
fn shared_copy_words_tuples_and_shared_tuples() {
    let (shared, flat) = build_and_measure(|b| {
        let one = b.small(1)?;
        let two = b.small(2)?;
        b.tuple(&[one, two])
    });
    assert_eq!(shared, 3);
    assert_eq!(flat, 3);

    let (shared, flat) = build_and_measure(|b| {
        let one = b.small(1)?;
        let two = b.small(2)?;
        let t = b.tuple(&[one, two])?;
        b.tuple(&[t, t])
    });
    assert_eq!(shared, 6);
    assert_eq!(flat, 9);
}

#[test]
fn independent_flat_maps_keep_distinct_key_tuples() {
    let (shared, flat) = build_and_measure(|b| {
        let k1 = b.small(1)?;
        let k2 = b.small(2)?;
        let v1 = b.small(10)?;
        let v2 = b.small(20)?;
        let v3 = b.small(30)?;
        let v4 = b.small(40)?;
        let m1 = b.canonical_map_from_destination_ordered_roots(&[(k1, v1), (k2, v2)])?;
        let m2 = b.canonical_map_from_destination_ordered_roots(&[(k1, v3), (k2, v4)])?;
        b.tuple(&[m1, m2])
    });
    // Tuple: 3 words.
    // M1: 3 + 2 (container) + 1 + 2 (keys) = 8 words.
    // M2 has its own independently constructed keys tuple as well.
    // Equal keys alone do not establish shared allocation identity.
    // Total shared: 3 + 8 + 8 = 19 words.
    // Flat: 3 + 8 + 8 = 19 words.
    assert_eq!(shared, 19);
    assert_eq!(flat, 19);
}

#[test]
fn flat_replacement_shared_size_counts_its_original_keys_tuple_once() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let base = RegionSetFragmentInstallVHeapBase::default();
    let original = PreparedTermBuildPlan::build(0, |builder, _| {
        let key1 = builder.small(1)?;
        let key2 = builder.small(2)?;
        let value1 = builder.small(10)?;
        let value2 = builder.small(20)?;
        let map = builder
            .canonical_map_from_destination_ordered_roots(&[(key1, value1), (key2, value2)])?;
        builder.select_result(map)
    })
    .unwrap()
    .prepare_same_vm_process_term_build_with_transient_pins(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        0,
        0,
    )
    .unwrap();
    let original = owner
        .install_prepared_term_build(&domain.lease, Box::new([]), base, original)
        .unwrap()
        .exported_root;
    let key = ExecutionWord::small(1).unwrap();
    let value = ExecutionWord::small(30).unwrap();
    let receipt = owner
        .prepare_map_update_point_receipt(
            &domain.lease,
            1,
            0,
            original,
            1,
            key,
            2,
            value,
            0,
            PreparedMapUpdatePointRoute::FlatReplace {
                pair: 0,
                pair_count: 2,
            },
        )
        .unwrap();
    let RegionSetMapUpdatePointCommit::Changed {
        rewritten_existing_roots: roots,
        ..
    } = owner
        .install_prepared_map_update_point_with_binary_baseline(
            &domain.lease,
            1,
            Box::new([original, key, value, original]),
            receipt,
            None,
            base,
        )
        .unwrap()
    else {
        panic!("the changed value produces a replacement map");
    };
    let pair = PreparedTermBuildPlan::build(2, |builder, roots| {
        let original = builder.existing(roots.get(0).unwrap())?;
        let replacement = builder.existing(roots.get(1).unwrap())?;
        let pair = builder.tuple(&[original, replacement])?;
        builder.select_result(pair)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(2, Box::new([0, 1])).unwrap(),
    )
    .unwrap();
    let pair = owner
        .install_prepared_term_build(&domain.lease, Box::new([roots[3], roots[0]]), base, pair)
        .unwrap()
        .exported_root;
    owner
        .with_owner_term_ref(pair, |term| {
            // Two five-word map heads, one three-word keys tuple, and the pair.
            assert_eq!(term.shared_copy_words(), Ok(16));
            assert_eq!(term.flat_copy_words(), Ok(19));
        })
        .unwrap();
}

#[test]
fn shared_copy_words_leased_binaries_share_bin_ref() {
    let (shared, flat) = build_and_measure(|b| {
        let bin = b.binary(crate::OwnedBinaryBytes::from_vec(vec![0x42; 128]))?;
        b.tuple(&[bin, bin])
    });
    // Tuple: 3 words.
    // First bin: 5 (sub-bits) + 3 (BinRef) = 8 words.
    // Second bin: identical locus, skipped = 0 words.
    // Total shared: 3 + 8 = 11 words.
    // Flat: 3 + 8 + 8 = 19 words.
    assert_eq!(shared, 11);
    assert_eq!(flat, 19);
}

#[test]
fn shared_copy_words_excludes_published_literal_area() {
    let domain = Domain::new();
    let mut sender = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let literal = EtfTerm::Tuple(vec![EtfTerm::SmallInteger(7), EtfTerm::SmallInteger(9)]);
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
        .expect("the module image owns a literal area")
        .clone();
    area.enable_admission().unwrap();
    let base = RegionSetFragmentInstallVHeapBase::default();
    let root = sender
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([]),
            prepare_module_literal_batch(&cohort, &[0], &domain.lease),
            base,
        )
        .unwrap()
        .exported_roots[0];
    {
        let source = LiveB5Source::open_region_set_detach(&sender).unwrap();
        assert_eq!(source.descriptor.cold_len, 1);
        let DecodedExecutionWord::External(reference) = root.decode().unwrap() else {
            panic!("the published tuple root uses its area's cold binding");
        };
        let (_, bound_area) = source
            .literal_area_binding(reference, RelocationWordLocation::Root(0))
            .unwrap();
        assert!(bound_area.same_source(&area));
        let coordinate = bound_area
            .resolve_external_root(reference)
            .expect("the checked word names the public tuple root");
        assert_eq!(bound_area.root_coordinate(0), Some(coordinate));
    }

    let shared = sender
        .with_term_ref(&domain.lease, root, |term| term.shared_copy_words())
        .unwrap()
        .unwrap();
    assert_eq!(shared, 0);

    let plan = PreparedTermBuildPlan::build(1, |b, roots| {
        let lit = b.existing(roots.get(0).unwrap())?;
        let num = b.small(42)?;
        let tuple = b.tuple(&[lit, num])?;
        b.select_result(tuple)
    })
    .unwrap()
    .prepare_same_vm_process_term_build_with_transient_pins(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        0,
        1,
    )
    .unwrap();
    let envelope_root = sender
        .install_prepared_term_build(&domain.lease, Box::new([root]), base, plan)
        .unwrap()
        .exported_root;

    let shared_env = sender
        .with_term_ref(&domain.lease, envelope_root, |term| {
            term.shared_copy_words()
        })
        .unwrap()
        .unwrap();
    let flat_env = sender
        .with_term_ref(&domain.lease, envelope_root, |term| term.flat_copy_words())
        .unwrap()
        .unwrap();
    // Envelope tuple is 3 words. Literal within it is excluded from shared copy words.
    assert_eq!(shared_env, 3);
    // Flat size includes the literal tuple (3 + 3 = 6 words).
    assert_eq!(flat_env, 6);
}

#[test]
fn shared_copy_words_skips_literal_area_cons_under_runtime_tuple() {
    let domain = Domain::new();
    let literal = EtfTerm::List {
        elements: vec![EtfTerm::SmallInteger(7), EtfTerm::SmallInteger(9)],
        tail: Box::new(EtfTerm::Nil),
    };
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
        .expect("the activated list retains its immutable area")
        .enable_admission()
        .unwrap();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let list = owner
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([]),
            prepare_module_literal_batch(&cohort, &[0], &domain.lease),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap()
        .exported_roots[0];
    let DecodedExecutionWord::External(reference) = list.decode().unwrap() else {
        panic!("the admitted list uses its literal-area binding");
    };
    assert_eq!(reference.kind(), ExternalKind::Cons);
    assert_eq!(
        owner
            .with_term_ref(&domain.lease, list, |term| term.shared_copy_words())
            .unwrap()
            .unwrap(),
        0
    );
    let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
        let list = builder.existing(roots.get(0).unwrap())?;
        let envelope = builder.tuple(&[list, list])?;
        builder.select_result(envelope)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([0])).unwrap(),
    )
    .unwrap();
    let envelope = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([list]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap()
        .exported_root;
    assert_eq!(
        owner
            .with_term_ref(&domain.lease, envelope, |term| term.shared_copy_words())
            .unwrap()
            .unwrap(),
        3
    );
    owner.close();
}

#[test]
fn heap_word_observation_excludes_published_literal_area_descendants() {
    let domain = Domain::new();
    let mut sender = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let literal = EtfTerm::Tuple(vec![
        EtfTerm::SmallInteger(1),
        EtfTerm::Tuple(vec![EtfTerm::SmallInteger(2), EtfTerm::SmallInteger(3)]),
        EtfTerm::List {
            elements: vec![EtfTerm::SmallInteger(4), EtfTerm::SmallInteger(5)],
            tail: Box::new(EtfTerm::Nil),
        },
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
        .expect("the module image owns a literal area")
        .enable_admission()
        .unwrap();
    let base = RegionSetFragmentInstallVHeapBase::default();
    let root = sender
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([]),
            prepare_module_literal_batch(&cohort, &[0], &domain.lease),
            base,
        )
        .unwrap()
        .exported_roots[0];

    assert_eq!(sender.heap_word_observation().young_words, 0);
    assert_heap_stock_matches_census(&sender);

    let plan = PreparedTermBuildPlan::build(1, |b, roots| {
        let lit = b.existing(roots.get(0).unwrap())?;
        let num = b.small(42)?;
        let tuple = b.tuple(&[lit, num])?;
        b.select_result(tuple)
    })
    .unwrap()
    .prepare_same_vm_process_term_build_with_transient_pins(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        0,
        1,
    )
    .unwrap();
    let _envelope_root = sender
        .install_prepared_term_build(&domain.lease, Box::new([root]), base, plan)
        .unwrap()
        .exported_root;

    assert_eq!(sender.heap_word_observation().young_words, 3);
    assert_heap_stock_matches_census(&sender);
}

#[test]
fn canonical_empty_tuple_builder_clone_and_gc_have_zero_destination_extents() {
    let domain = Domain::new();
    let foreign = Domain::new();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let prepared = PreparedTermBuildPlan::build(0, |builder, _| {
        let empty = builder.tuple(&[])?;
        builder.select_result(empty)
    })
    .unwrap()
    .prepare_same_vm_process_term_build_with_transient_pins(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        0,
        0,
    )
    .unwrap();
    let root = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            prepared,
        )
        .unwrap()
        .exported_root;
    assert_eq!(root, ExecutionWord::empty_tuple());
    let source = LiveB5Source::open(&owner).unwrap();
    assert_eq!(
        (
            source.descriptor.young_len,
            source.descriptor.old_len,
            source.descriptor.young_capacity,
            source.descriptor.old_capacity,
            source.descriptor.cold_len,
            source.descriptor.cold_capacity
        ),
        (0, 0, 0, 0, 0, 0)
    );
    owner
        .with_term_ref(&domain.lease, root, |term| {
            assert_eq!(term.tuple_arity(), Ok(Some(0)));
            assert_eq!(term.class(), Ok(LexicalTermClass::Tuple { arity: 0 }));
            assert_eq!(term.shared_copy_words(), Ok(0));
            assert_eq!(term.flat_copy_words(), Ok(0));
            assert!(matches!(
                term.with_tuple_element(0, |_| ()),
                Err(RegionSetTermProjectionRejection::TupleIndexOutOfBounds { index: 0, arity: 0 })
            ));
        })
        .unwrap();
    assert!(owner.with_term_ref(&foreign.lease, root, |_| ()).is_err());
    for mode in [B5CollectionMode::Minor, B5CollectionMode::Full] {
        let collected = owner
            .collect_stopped_for(&domain.lease, Box::new([root]), mode, None)
            .ok()
            .expect("canonical empty tuple survives each collection kind");
        assert_eq!(collected.roots.as_ref(), [root]);
        assert_eq!(collected.owner.generation_word_lens(), (0, 0));
        owner = collected.owner;
    }
    let mut receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let copy = receiver
        .try_copy_resident_graph_from(
            &owner,
            &domain.lease,
            &[root],
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap()
        .unwrap();
    assert_eq!(copy.exported_root, root);
    assert_eq!(receiver.generation_word_lens(), (0, 0));
    receiver.close();
    owner.close();
}

#[test]
fn canonical_empty_tuple_matches_legacy_tuple_and_sorts_before_nonempty_tuple() {
    let domain = Domain::new();
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: direct_input(1, DirectStartShape::Boxed),
            old: direct_input_with_capacity(2, 3, DirectStartShape::Boxed),
            resident_descriptors: Box::new([]),
            descriptor_capacity: 0,
        },
    )
    .unwrap();
    let legacy = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let root = ExecutionWord::empty_tuple();
    let nonempty = owner
        .direct_execution_word_for_test(DirectSpace::Old, 0, DirectKind::Boxed)
        .unwrap();
    assert!(!is_immediate_execution_word(root));
    owner
        .with_term_ref(&domain.lease, root, |empty| {
            owner
                .with_term_ref(&domain.lease, legacy, |old| {
                    assert_eq!(empty.exact_equal(&old), Ok(true));
                    assert_eq!(old.exact_equal(&empty), Ok(true));
                    assert_eq!(empty.total_cmp(&old), Ok(core::cmp::Ordering::Equal));
                    assert_eq!(old.total_cmp(&empty), Ok(core::cmp::Ordering::Equal));
                    for limit in [0, 1] {
                        assert_eq!(empty.bounded_structural_len(limit), Ok(0));
                        assert_eq!(old.bounded_structural_len(limit), Ok(0));
                    }
                })
                .unwrap();
            owner
                .with_term_ref(&domain.lease, nonempty, |one| {
                    assert_eq!(empty.total_cmp(&one), Ok(core::cmp::Ordering::Less));
                    assert_eq!(one.total_cmp(&empty), Ok(core::cmp::Ordering::Greater));
                    assert_eq!(empty.arithmetic_cmp(&one), Ok(core::cmp::Ordering::Less));
                    assert_eq!(one.arithmetic_cmp(&empty), Ok(core::cmp::Ordering::Greater));
                })
                .unwrap();
            owner
                .with_term_ref(&domain.lease, ExecutionWord::nil(), |nil| {
                    assert_eq!(empty.exact_equal(&nil), Ok(false));
                    assert_eq!(empty.total_cmp(&nil), Ok(core::cmp::Ordering::Less));
                })
                .unwrap();
        })
        .unwrap();
    let cohort = domain
        .lease
        .activate_module_literal_image(&[], module_literal_activation_identity(), |atom| {
            Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom))
        })
        .unwrap();
    let capability = cohort.lexical_semantic_capability();
    for (left, right, purpose, expected) in [
        (
            root,
            legacy,
            PreparedLexicalSemanticPurpose::ExactEquality,
            PreparedLexicalSemanticResult::Equality(true),
        ),
        (
            legacy,
            root,
            PreparedLexicalSemanticPurpose::ExactEquality,
            PreparedLexicalSemanticResult::Equality(true),
        ),
        (
            root,
            nonempty,
            PreparedLexicalSemanticPurpose::TotalOrder,
            PreparedLexicalSemanticResult::Ordering(core::cmp::Ordering::Less),
        ),
        (
            nonempty,
            root,
            PreparedLexicalSemanticPurpose::ArithmeticOrder,
            PreparedLexicalSemanticResult::Ordering(core::cmp::Ordering::Greater),
        ),
    ] {
        let mut workspace = PreparedLexicalSemanticWorkspace::new();
        workspace.try_reserve_pair_capacity(1, 0).unwrap();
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
                    workspace.try_reserve_pending_pair_capacity().unwrap()
                }
                PreparedLexicalSemanticWorkspaceProgress::Ready { result, .. } => {
                    assert_eq!(result, expected);
                    break;
                }
            }
        }
    }
    let mut receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let copied = receiver
        .try_copy_resident_graph_from(
            &owner,
            &domain.lease,
            &[legacy],
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap()
        .unwrap();
    assert_eq!(copied.exported_root, root);
    assert_eq!(receiver.generation_word_lens(), (0, 0));
    receiver.close();
    owner.close();
}

#[test]
fn canonical_empty_tuple_nested_update_counts_only_outer_destination() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
        let source = builder.existing(roots.get(0).unwrap())?;
        let updated = builder.tuple_update(source, 0, &[])?;
        let result = builder.tuple(&[updated])?;
        builder.select_result(result)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([0])).unwrap(),
    )
    .unwrap();
    let commit = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([ExecutionWord::empty_tuple()]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap();
    assert_eq!(
        (
            commit.constructed_objects,
            commit.constructed_words,
            commit.allocation_words
        ),
        (1, 2, 2)
    );
    assert_eq!(owner.young_word_len(), 2);
    owner.close();
}

#[test]
fn canonical_empty_tuple_module_inline_and_update_keep_zero_storage() {
    let domain = Domain::new();
    let literal = EtfTerm::Tuple(vec![]);
    let cohort = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&literal)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    assert_eq!(cohort.len(), 1);
    assert_eq!(cohort.roles().len(), 1);
    cohort
        .select_role(&cohort.roles()[0])
        .unwrap()
        .with_term_ref(|term| {
            assert!(matches!(
                term.with_tuple_element(0, |_| ()),
                Err(RegionSetTermProjectionRejection::TupleIndexOutOfBounds { index: 0, arity: 0 })
            ));
        })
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
    assert_eq!(root, ExecutionWord::empty_tuple());
    let source = LiveB5Source::open(&owner).unwrap();
    assert_eq!(
        (source.descriptor.young_len, source.descriptor.cold_len),
        (0, 0)
    );
    for (source, valid) in [(root, true), (ExecutionWord::small(7).unwrap(), false)] {
        let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
            let source = builder.existing(roots.get(0).unwrap())?;
            let updated = builder.tuple_update(source, 0, &[])?;
            builder.select_result(updated)
        })
        .unwrap()
        .prepare_same_vm_process_term_build(
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
            TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([0])).unwrap(),
        )
        .unwrap();
        let result = owner.install_prepared_term_build(
            &domain.lease,
            Box::new([source]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        );
        if valid {
            assert_eq!(result.unwrap().exported_root, root);
        } else {
            assert!(matches!(
                result,
                Err(RegionSetTermBuildRejection::TupleUpdateSource {
                    expected: 0,
                    observed: None
                })
            ));
        }
        assert_eq!(owner.generation_word_lens(), (0, 0));
    }
    owner.close();
}

fn owner_with_map_capacity(domain: &Domain) -> RegionSetOwner {
    RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: direct_input_with_capacity(0, 512, DirectStartShape::Boxed),
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            descriptor_capacity: 0,
        },
    )
    .unwrap()
}

fn promote_32_pair_map(
    owner: &mut RegionSetOwner,
    domain: &Domain,
    roots: Box<[ExecutionWord]>,
) -> ExecutionWord {
    promote_32_pair_map_with_hashes(owner, domain, roots, (0_u64..32).collect(), 32)
}

fn promote_32_pair_map_with_hashes(
    owner: &mut RegionSetOwner,
    domain: &Domain,
    roots: Box<[ExecutionWord]>,
    hashes: Vec<u64>,
    incoming_hash: u64,
) -> ExecutionWord {
    assert_eq!(hashes.len(), 32);
    assert!(roots.len() >= 4);
    let source = roots[1];
    let key = roots[2];
    let value = roots[3];
    let promotion =
        PreparedMapUpdateFlatPromotion::new(hashes, (0_usize..33).collect(), 32).unwrap();
    let receipt = owner
        .prepare_map_update_point_receipt(
            &domain.lease,
            300,
            1,
            source,
            2,
            key,
            3,
            value,
            incoming_hash,
            PreparedMapUpdatePointRoute::FlatPromote {
                insertion: 32,
                pair_count: 32,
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
            300,
            roots,
            receipt,
            Some(promotion),
        )
        .unwrap()
    else {
        panic!("the thirty-third key promotes the FlatMap to a direct HAMT")
    };
    assert_eq!(result_root_ordinal, 1);
    rewritten_existing_roots[result_root_ordinal]
}

fn small_direct_hamt(domain: &Domain) -> (RegionSetOwner, ExecutionWord) {
    small_direct_hamt_with_hashes(domain, (0_u64..32).collect(), 32)
}

fn small_direct_hamt_with_hashes(
    domain: &Domain,
    hashes: Vec<u64>,
    incoming_hash: u64,
) -> (RegionSetOwner, ExecutionWord) {
    let mut owner = owner_with_map_capacity(domain);
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let mut pairs = Vec::new();
        for key in 0_i64..32 {
            pairs.push((builder.small(key)?, builder.small(key + 100)?));
        }
        let map = builder.canonical_map_from_destination_ordered_roots(&pairs)?;
        builder.select_result(map)
    })
    .unwrap()
    .prepare_same_vm_process_term_build_with_transient_pins(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        0,
        0,
    )
    .unwrap();
    let source = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap()
        .exported_root;
    let key = ExecutionWord::small(32).unwrap();
    let value = ExecutionWord::small(132).unwrap();
    let map = promote_32_pair_map_with_hashes(
        &mut owner,
        domain,
        Box::new([source, source, key, value]),
        hashes,
        incoming_hash,
    );
    (owner, map)
}

fn shared_words(owner: &RegionSetOwner, domain: &Domain, root: ExecutionWord) -> u64 {
    owner
        .with_term_ref(&domain.lease, root, |term| term.shared_copy_words())
        .unwrap()
        .unwrap()
}

fn pair_of_map_roots(
    owner: &mut RegionSetOwner,
    domain: &Domain,
    original: ExecutionWord,
    updated: ExecutionWord,
) -> ExecutionWord {
    let plan = PreparedTermBuildPlan::build(2, |builder, roots| {
        let original = builder.existing(roots.get(0).unwrap())?;
        let updated = builder.existing(roots.get(1).unwrap())?;
        let pair = builder.tuple(&[original, updated])?;
        builder.select_result(pair)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(2, Box::new([0, 1])).unwrap(),
    )
    .unwrap();
    owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([original, updated]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap()
        .exported_root
}

fn direct_hamt_words_and_nonzero_area_offset(
    owner: &RegionSetOwner,
    root: ExecutionWord,
) -> (u64, bool) {
    use super::map_allocation::{
        DirectHamtNodeRef, DirectMapAllocationKind as Kind, DirectMapAllocationView,
        LiteralAreaMapAllocationView, direct_hamt_child,
    };

    let source = LiveB5Source::open_region_set_detach(owner).unwrap();
    let (map_root, _) = owner
        .map_update_direct_hamt_shape(root)
        .unwrap()
        .expect("the updated map is a direct HAMT");
    let mut nodes = vec![map_root];
    let mut visited = std::collections::HashSet::new();
    let mut words = 0_u64;
    let mut nonzero_area_offset = false;
    while let Some(node) = nodes.pop() {
        if !visited.insert(node) {
            continue;
        }
        match node {
            DirectHamtNodeRef::Process { space, start, kind } => {
                let view = DirectMapAllocationView::at(&source, space, start)
                    .unwrap()
                    .expect("each process node is a checked map allocation");
                assert_eq!(view.kind(), kind);
                words = words.checked_add(view.semantic_words()).unwrap();
                let child_count = match kind {
                    Kind::HamtHead { bitmap, .. } | Kind::Bitmap { bitmap } => {
                        bitmap.count_ones() as usize
                    }
                    Kind::Collision { entry_count } => entry_count,
                    Kind::Leaf => 0,
                    Kind::FlatMap { .. } => panic!("a direct HAMT contains no FlatMap nodes"),
                };
                for ordinal in 0..child_count {
                    nodes.push(direct_hamt_child(&source, node, ordinal).unwrap());
                }
            }
            DirectHamtNodeRef::LiteralArea {
                reference,
                generation,
                kind,
            } => {
                let location = RelocationWordLocation::Root(reference.word_offset() as usize);
                let view =
                    LiteralAreaMapAllocationView::at(&source, reference, kind, location).unwrap();
                assert_eq!(view.generation(), generation);
                assert_eq!(view.kind(), kind);
                nonzero_area_offset |= reference.word_offset() > 0;
            }
        }
    }
    (words, nonzero_area_offset)
}

#[test]
fn direct_hamt_shared_size_counts_unshared_words_and_survives_relocation() {
    let domain = Domain::new();
    let (mut owner, mut map) = small_direct_hamt(&domain);

    // The sequential hashes route two entries through each root slot, with
    // three entries in slot zero. The checked graph has one head, sixteen
    // bitmap nodes, and thirty-three leaf cons cells.
    assert_eq!(shared_words(&owner, &domain, map), 133);

    for mode in [B5CollectionMode::Minor, B5CollectionMode::Full] {
        let collected = owner
            .collect_stopped_for(&domain.lease, Box::new([map]), mode, None)
            .ok()
            .expect("the promoted direct HAMT survives collection");
        owner = collected.owner;
        map = collected.roots[0];
        assert_eq!(shared_words(&owner, &domain, map), 133);
    }
    owner.close();
}

#[test]
fn direct_hamt_shared_size_counts_compound_keys_and_nested_maps_once() {
    let domain = Domain::new();
    let mut owner = owner_with_map_capacity(&domain);
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let seven = builder.small(7)?;
        let eight = builder.small(8)?;
        let child = builder.tuple(&[seven, eight])?;
        let nested = builder.canonical_map_from_destination_ordered_roots(&[(child, child)])?;
        let nine = builder.small(9)?;
        let compound_key = builder.tuple(&[child, nine])?;
        let mut pairs = Vec::new();
        for key in 0_i64..32 {
            pairs.push((builder.small(key)?, nested));
        }
        let map = builder.canonical_map_from_destination_ordered_roots(&pairs)?;
        let roots = builder.tuple(&[map, compound_key, nested])?;
        builder.select_result(roots)
    })
    .unwrap()
    .prepare_same_vm_process_term_build_with_transient_pins(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        0,
        0,
    )
    .unwrap();
    let bundle = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap()
        .exported_root;
    let [source, key, value] = owner
        .with_term_ref(&domain.lease, bundle, |term| {
            [
                term.tuple_element_word(0).unwrap().unwrap(),
                term.tuple_element_word(1).unwrap().unwrap(),
                term.tuple_element_word(2).unwrap().unwrap(),
            ]
        })
        .unwrap();
    let map = promote_32_pair_map(&mut owner, &domain, Box::new([bundle, source, key, value]));

    // HAMT 133, nested one-entry FlatMap plus its key tuple and shared child
    // (9), and the compound key tuple (3). Both map roles reuse the child.
    assert_eq!(shared_words(&owner, &domain, map), 145);
    owner.close();
}

#[test]
fn direct_hamt_shared_size_counts_shared_path_copies_once() {
    let domain = Domain::new();
    let (mut owner, original) = small_direct_hamt(&domain);
    let key = ExecutionWord::small(0).unwrap();
    let replacement = ExecutionWord::small(999).unwrap();
    let receipt = owner
        .prepare_map_update_point_receipt(
            &domain.lease,
            301,
            1,
            original,
            2,
            key,
            3,
            replacement,
            0,
            PreparedMapUpdatePointRoute::DirectHamtReplace {
                candidate: 0,
                pair_count: 33,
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
            301,
            Box::new([original, original, key, replacement]),
            receipt,
        )
        .unwrap()
    else {
        panic!("changing one HAMT value creates a path-copied map root")
    };
    let updated = rewritten_existing_roots[result_root_ordinal];
    assert_eq!(shared_words(&owner, &domain, original), 133);
    assert_eq!(shared_words(&owner, &domain, updated), 133);

    let pair = pair_of_map_roots(&mut owner, &domain, original, updated);
    // The changed root and its key-zero path are new. The other fifteen
    // bitmap branches and their leaves, plus two leaves under branch zero,
    // retain their original allocation identities.
    assert_eq!(shared_words(&owner, &domain, pair), 160);
    assert_heap_stock_matches_census(&owner);
    let mut roots: Box<[ExecutionWord]> = Box::new([pair]);
    for mode in [
        B5CollectionMode::Minor,
        B5CollectionMode::Minor,
        B5CollectionMode::Full,
    ] {
        let collected = owner
            .collect_stopped_for(&domain.lease, roots, mode, None)
            .ok()
            .expect("retained sibling maps survive collection");
        owner = collected.owner;
        roots = collected.roots;
        assert_eq!(shared_words(&owner, &domain, roots[0]), 160);
        assert_heap_stock_matches_census(&owner);
    }
    owner.close();
}

#[test]
fn direct_hamt_shared_size_counts_full_hash_collision_nodes_and_shared_leaves() {
    use super::map_allocation::{DirectMapAllocationKind as Kind, direct_hamt_child, node_kind};

    let domain = Domain::new();
    let (mut owner, original) = small_direct_hamt_with_hashes(&domain, vec![7; 32], 7);

    let live = LiveB5Source::open_region_set_detach(&owner).unwrap();
    let (mut node, pair_count) = owner
        .map_update_direct_hamt_shape(original)
        .unwrap()
        .expect("the promoted map is a direct HAMT");
    assert_eq!(pair_count, 33);
    let mut depth = 0;
    loop {
        match node_kind(node) {
            Kind::HamtHead { bitmap, .. } | Kind::Bitmap { bitmap } => {
                assert_eq!(bitmap.count_ones(), 1);
                node = direct_hamt_child(&live, node, 0).unwrap();
                depth += 1;
            }
            Kind::Collision { entry_count } => {
                assert_eq!(depth, 16);
                assert_eq!(entry_count, 33);
                break;
            }
            _ => panic!("identical full hashes route through a collision tuple"),
        }
    }
    assert_eq!(shared_words(&owner, &domain, original), 133);

    let key = ExecutionWord::small(0).unwrap();
    let replacement = ExecutionWord::small(999).unwrap();
    let receipt = owner
        .prepare_map_update_point_receipt(
            &domain.lease,
            303,
            1,
            original,
            2,
            key,
            3,
            replacement,
            7,
            PreparedMapUpdatePointRoute::DirectHamtReplace {
                candidate: 0,
                pair_count: 33,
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
            303,
            Box::new([original, original, key, replacement]),
            receipt,
        )
        .unwrap()
    else {
        panic!("changing one collision value creates a path-copied map root")
    };
    let updated = rewritten_existing_roots[result_root_ordinal];
    let pair = pair_of_map_roots(&mut owner, &domain, original, updated);
    // Every collision-path allocation is copied. The thirty-two unchanged
    // leaves retain their identities and are counted once across both roots.
    assert_eq!(shared_words(&owner, &domain, pair), 205);
    owner.close();
}

#[test]
fn direct_hamt_shared_size_excludes_nonzero_literal_area_nodes() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let (literal_tuple, _) = fragments.tuple_root(&[707, 709]);
    let mut pairs: Vec<_> = (0_i64..64)
        .map(|key| (persistent_small(key), persistent_small(key + 1)))
        .collect();
    pairs[63].1 = literal_tuple;
    let store =
        Arc::new(PersistentMapStore::from_hamt_pairs_last_wins(domain.vm.clone(), pairs).unwrap());
    let edge = PersistentNestedStoreEdge::from_shared(Arc::clone(&store));
    let (fragment, _) = seal_nested_store_owned_fragment(&domain.lease, &edge).unwrap();
    let mut owned: Vec<_> = fragment.into_owned_roots().unwrap().into_terms().collect();
    let version = publish_persistent_term_mutation(
        crate::ResidentPersistentTermStoreVersion::new(domain.owner.fragment_publication_domain())
            .put(
                OwnedTerm::portable_small(777).unwrap(),
                owned.pop().unwrap(),
            )
            .unwrap(),
    );
    owned.push(
        version
            .lookup(OwnedTerm::portable_small(777).unwrap())
            .unwrap()
            .unwrap(),
    );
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
    let (area_root, pair_count) = owner
        .map_update_direct_hamt_shape(source)
        .unwrap()
        .expect("the imported literal map retains a checked HAMT head");
    assert_eq!(pair_count, 64);
    assert!(matches!(
        area_root,
        super::map_allocation::DirectHamtNodeRef::LiteralArea { .. }
    ));
    // Keep an allocated tuple in key 63's literal leaf. The source zero and
    // updated-map comparison detect counting its Area descendants.
    assert_eq!(shared_words(&owner, &domain, source), 0);

    let key = ExecutionWord::small(0).unwrap();
    let value = ExecutionWord::small(999).unwrap();
    let hash = store
        .map_update_hash_for_test(&persistent_small(0))
        .unwrap();
    let live = LiveB5Source::open_region_set_detach(&owner).unwrap();
    let route = super::map_allocation::direct_hamt_point_route_from_node(
        &live,
        area_root,
        crate::otp_hamt::MapKeyHash64::from_raw(hash),
    )
    .unwrap();
    let candidate = (0..route.candidate_count())
        .find(|candidate| route.candidate_key(&live, *candidate).unwrap() == key)
        .expect("the source hash selects key zero");
    let receipt = owner
        .prepare_map_update_point_receipt(
            &domain.lease,
            302,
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
    let RegionSetMapUpdatePointCommit::Changed {
        rewritten_existing_roots,
        result_root_ordinal,
        ..
    } = owner
        .install_prepared_map_update_point(
            &domain.lease,
            302,
            Box::new([source, source, key, value]),
            receipt,
        )
        .unwrap()
    else {
        panic!("changing a literal map value creates a resident path copy")
    };
    let updated = rewritten_existing_roots[result_root_ordinal];
    let (direct_words, nonzero_area_offset) =
        direct_hamt_words_and_nonzero_area_offset(&owner, updated);
    assert!(
        nonzero_area_offset,
        "the resident path retains an area node at a nonzero offset"
    );
    assert_eq!(shared_words(&owner, &domain, updated), direct_words);
    drop(version);
    owner.close();
}
