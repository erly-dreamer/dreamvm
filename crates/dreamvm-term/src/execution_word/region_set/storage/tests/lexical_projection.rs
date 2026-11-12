//! Lexical projection tests.

use super::*;

#[test]
fn literal_area_classification_uses_the_public_value_semantics() {
    let domain = Domain::new();
    let cases = [
        (
            EtfTerm::List {
                elements: vec![EtfTerm::SmallInteger(7)],
                tail: Box::new(EtfTerm::Nil),
            },
            LexicalTermClass::ListCell,
        ),
        (
            EtfTerm::Tuple(vec![EtfTerm::SmallInteger(7)]),
            LexicalTermClass::Tuple { arity: 1 },
        ),
        (EtfTerm::Map(Vec::new()), LexicalTermClass::Map { pairs: 0 }),
        (
            EtfTerm::Map(vec![(EtfTerm::SmallInteger(7), EtfTerm::Nil)]),
            LexicalTermClass::Map { pairs: 1 },
        ),
        (
            EtfTerm::Map(
                (0..40)
                    .map(|key| (EtfTerm::SmallInteger(key), EtfTerm::Nil))
                    .collect(),
            ),
            LexicalTermClass::Map { pairs: 40 },
        ),
        (
            EtfTerm::BigInt(erly_etf::BigInt {
                sign: erly_etf::Sign::Positive,
                digits: vec![0x17; 16],
            }),
            LexicalTermClass::Integer,
        ),
        (
            EtfTerm::Float(erly_etf::EtfFloat::try_from(1.25).unwrap()),
            LexicalTermClass::Float,
        ),
        (
            EtfTerm::Binary(vec![0x12, 0x34, 0x56]),
            LexicalTermClass::Binary { bit_len: 24 },
        ),
        (
            EtfTerm::BitBinary(erly_etf::BitBinary::new(vec![0xa0], 3).unwrap()),
            LexicalTermClass::Binary { bit_len: 3 },
        ),
        (
            EtfTerm::Export(erly_etf::Export {
                module: Atom::known("maps"),
                function: Atom::known("remove"),
                arity: 2,
            }),
            LexicalTermClass::Function,
        ),
    ];
    let inputs = cases
        .iter()
        .map(|(value, _)| ModuleLiteralInput::etf(value))
        .collect::<Vec<_>>();
    let cohort = domain
        .lease
        .activate_module_literal_image(&inputs, module_literal_activation_identity(), |atom| {
            Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom))
        })
        .unwrap();
    cohort.enable_literal_area_admission_for_test();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let roles = (0..cases.len()).collect::<Vec<_>>();
    let commit = owner
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([]),
            prepare_module_literal_batch(&cohort, &roles, &domain.lease),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let source = LiveB5Source::open(&owner).unwrap();
    for (root, (value, expected)) in commit.exported_roots.iter().zip(&cases) {
        let DecodedExecutionWord::External(reference) = root.decode().unwrap() else {
            panic!("the imported literal must exercise its area binding: {value:?}")
        };
        source
            .literal_area_binding(reference, RelocationWordLocation::Root(0))
            .unwrap();
        assert_eq!(
            owner.owner_lexical_class(*root),
            Ok(Ok(*expected)),
            "{value:?}"
        );
        owner
            .with_owner_term_ref(*root, |term| {
                assert_eq!(term.class(), Ok(*expected), "{value:?}");
            })
            .unwrap();
    }
    owner.close();
}

#[test]
fn literal_area_list_and_tuple_slots_keep_children_and_refusals_atomic() {
    let domain = Domain::new();
    let literal = EtfTerm::List {
        elements: vec![
            EtfTerm::Tuple(vec![EtfTerm::SmallInteger(42), EtfTerm::SmallInteger(17)]),
            EtfTerm::SmallInteger(7),
        ],
        tail: Box::new(EtfTerm::Binary(vec![0x73])),
    };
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
    let commit = owner
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([]),
            prepare_module_literal_batch(&cohort, &[0], &domain.lease),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let original = commit.exported_roots[0];
    let DecodedExecutionWord::External(reference) = original.decode().unwrap() else {
        panic!("the list source must retain its area binding")
    };
    LiveB5Source::open(&owner)
        .unwrap()
        .literal_area_binding(reference, RelocationWordLocation::Root(0))
        .unwrap();
    let mut cursor = original;
    let mut tuple = ExecutionWord::nil();
    assert_eq!(
        owner.project_owner_list_cell_into(&mut cursor, &mut tuple),
        Ok(RegionSetResidentListCell::Cons)
    );
    assert_eq!(
        owner.owner_lexical_class(tuple),
        Ok(Ok(LexicalTermClass::Tuple { arity: 2 }))
    );
    let mut output = original;
    for (index, expected) in [(0, 42), (1, 17)] {
        assert_eq!(
            owner.project_owner_tuple_element_into(tuple, index, &mut output),
            Ok(true)
        );
        assert_eq!(output, ExecutionWord::small(expected).unwrap());
    }
    let before = output;
    assert_eq!(
        owner.project_owner_tuple_element_into(tuple, 2, &mut output),
        Err(RegionSetTermProjectionRejection::TupleIndexOutOfBounds { index: 2, arity: 2 })
    );
    assert_eq!(output, before);
    assert_eq!(
        owner.project_owner_tuple_element_into(cursor, 0, &mut output),
        Ok(false)
    );
    assert_eq!(output, before);
    assert_eq!(
        owner.project_owner_list_cell_into(&mut cursor, &mut output),
        Ok(RegionSetResidentListCell::Cons)
    );
    assert_eq!(output, ExecutionWord::small(7).unwrap());
    assert_eq!(
        owner.owner_lexical_class(cursor),
        Ok(Ok(LexicalTermClass::Binary { bit_len: 8 }))
    );
    let missing_slot = LiveB5Source::open(&owner).unwrap().descriptor.cold_len + 1;
    let missing = external_word(u32::try_from(missing_slot).unwrap());
    for mut source in [cursor, tuple, ExecutionWord::nil(), missing] {
        let before = (source, output);
        let result = owner.project_owner_list_cell_into(&mut source, &mut output);
        if before.0 == missing {
            assert!(result.is_err());
        } else {
            assert_eq!(
                result,
                Ok(if before.0 == ExecutionWord::nil() {
                    RegionSetResidentListCell::Nil
                } else {
                    RegionSetResidentListCell::Improper
                })
            );
        }
        assert_eq!((source, output), before);
    }
    let before = output;
    assert!(
        owner
            .project_owner_tuple_element_into(missing, 0, &mut output)
            .is_err()
    );
    assert_eq!(output, before);
    owner.close();
}

#[test]
fn lexical_numeric_and_callable_projections_are_scalar_and_otp_compatible() {
    let domain = Domain::new();
    let mut overflow_limbs = vec![0_u64; 17];
    overflow_limbs[16] = 1;
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: {
                let mut young = FreshDirectInput::empty();
                append_direct_object(&mut young, direct_float_words(-0.0));
                young
            },
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(big_int(
                    ResidentBigIntSign::Positive,
                    &[0x8000_0000_0000_0001, 0x0010_0000_0000_0000],
                )),
                Some(big_int(ResidentBigIntSign::Positive, &overflow_limbs)),
                Some(big_int(ResidentBigIntSign::Negative, &[0, 1])),
                Some(fun(&domain, Box::new([]))),
                Some(external_fun(9)),
            ]
            .into_boxed_slice(),
            descriptor_capacity: 5,
        },
    )
    .unwrap();

    let float_root = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    owner
        .with_term_ref(&domain.lease, float_root, |term| {
            assert_eq!(
                term.exact_f64().unwrap().map(f64::to_bits),
                Some((-0.0_f64).to_bits())
            );
            assert_eq!(term.fconv_f64().unwrap(), LexicalFconvF64::Value(-0.0));
        })
        .unwrap();
    owner
        .with_term_ref(&domain.lease, external_word(1), |term| {
            let LexicalFconvF64::Value(value) = term.fconv_f64().unwrap() else {
                panic!("the canonical bignum must remain finite")
            };
            assert_eq!(value.to_bits(), 0x4730_0000_0000_0000);
            assert_eq!(
                term.function_arity_argument().unwrap(),
                LexicalFunctionArityArgument::NeverMatches
            );
        })
        .unwrap();
    owner
        .with_term_ref(&domain.lease, external_word(2), |term| {
            assert_eq!(term.fconv_f64().unwrap(), LexicalFconvF64::Badarith);
        })
        .unwrap();
    owner
        .with_term_ref(&domain.lease, external_word(3), |term| {
            assert_eq!(
                term.function_arity_argument().unwrap(),
                LexicalFunctionArityArgument::Invalid
            );
        })
        .unwrap();
    owner
        .with_term_ref(&domain.lease, external_word(4), |term| {
            assert_eq!(term.callable_arity().unwrap(), Some(2));
            assert_eq!(term.exact_f64().unwrap(), None);
        })
        .unwrap();
    owner
        .with_term_ref(&domain.lease, external_word(5), |term| {
            assert_eq!(term.callable_arity().unwrap(), Some(9));
        })
        .unwrap();
    owner
        .with_term_ref(&domain.lease, ExecutionWord::small(3).unwrap(), |term| {
            assert_eq!(term.fconv_f64().unwrap(), LexicalFconvF64::Value(3.0));
            assert_eq!(
                term.function_arity_argument().unwrap(),
                LexicalFunctionArityArgument::Exact(3)
            );
        })
        .unwrap();
    owner
        .with_term_ref(&domain.lease, ExecutionWord::nil(), |term| {
            assert_eq!(term.fconv_f64().unwrap(), LexicalFconvF64::Badarith);
            assert_eq!(term.callable_arity().unwrap(), None);
            assert_eq!(
                term.function_arity_argument().unwrap(),
                LexicalFunctionArityArgument::Invalid
            );
        })
        .unwrap();
    owner.close();
}

#[test]
fn lexical_resource_projection_clones_exact_identity_and_closed_state() {
    let domain = Domain::new();
    let (resource_ref, close_calls, drops) = resource_fixture(None);
    let alias = resource_ref.clone();
    let owner = RegionSetOwner::build(&domain.lease, resource_only_input(resource_ref, 1)).unwrap();

    owner
        .with_term_ref(&domain.lease, external_word(1), |term| {
            let projected = term
                .as_resource_ref()
                .expect("the resident descriptor is well formed")
                .expect("the resident term is a resource");
            assert!(projected.ptr_eq(&alias));
            assert!(!projected.is_closed());
            projected.close();
        })
        .unwrap();
    assert!(alias.is_closed());
    assert_eq!(close_calls.load(Ordering::SeqCst), 1);

    owner
        .with_term_ref(&domain.lease, ExecutionWord::nil(), |term| {
            assert!(term.as_resource_ref().unwrap().is_none());
        })
        .unwrap();
    owner.close();
    drop(alias);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

#[test]
fn resident_tagged_tuple_projection_checks_arity_and_canonical_tag() {
    let domain = Domain::new();
    let tag = atom_registry::intern("selected_tagged_tuple");
    let other = atom_registry::intern("selected_other_tag");
    let mut young = direct_input(3, DirectStartShape::Boxed);
    young.words[1] = ObjectStorageWord::execution(
        ExecutionWord::atom(tag.index()).expect("canonical tag index fits"),
    );
    young.words[2] =
        ObjectStorageWord::execution(ExecutionWord::small(41).expect("small value fits"));
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young,
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            descriptor_capacity: 0,
        },
    )
    .unwrap();
    let tuple = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();

    owner
        .with_term_ref(&domain.lease, tuple, |term| {
            assert!(term.is_tagged_tuple(2, &tag).unwrap());
            assert!(!term.is_tagged_tuple(1, &tag).unwrap());
            assert!(!term.is_tagged_tuple(2, &other).unwrap());
        })
        .unwrap();
    owner
        .with_term_ref(
            &domain.lease,
            ExecutionWord::atom(tag.index()).unwrap(),
            |term| assert!(!term.is_tagged_tuple(2, &tag).unwrap()),
        )
        .unwrap();
    owner.close();
}

#[test]
fn live_equivalent_equality_keeps_map_keys_exact_across_shared_roles() {
    let domain = Domain::new();
    let small = ExecutionWord::small(1).unwrap();
    let flat = |key, value| {
        Some(ResidentDescriptorInput::FlatMap(
            ResidentFlatMapDescriptor::new(
                1,
                FlatMapPhysicalOrder::CanonicalAtBuild,
                vec![key, value].into_boxed_slice(),
            )
            .unwrap(),
        ))
    };
    let mut young = FreshDirectInput::empty();
    append_direct_object(&mut young, direct_float_words(1.0));
    let left_tuple = append_direct_object(
        &mut young,
        [
            ObjectStorageWord::header(ObjectKind::Tuple, 2).unwrap(),
            ObjectStorageWord::execution(external_word(1)),
            ObjectStorageWord::execution(external_word(4)),
        ],
    );
    let right_tuple = append_direct_object(
        &mut young,
        [
            ObjectStorageWord::header(ObjectKind::Tuple, 2).unwrap(),
            ObjectStorageWord::execution(external_word(3)),
            ObjectStorageWord::execution(external_word(5)),
        ],
    );
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young,
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                flat(small, small),
                flat(nil_word(), nil_word()),
                flat(small, nil_word()),
                flat(external_word(1), small),
                flat(external_word(3), small),
            ]
            .into_boxed_slice(),
            descriptor_capacity: 5,
        },
    )
    .unwrap();
    let float_root = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    for (slot, child) in [(2, 0), (2, 1), (3, 1)] {
        owner
            .overwrite_descriptor_child_for_test(NonZeroU32::new(slot).unwrap(), child, float_root)
            .unwrap();
    }
    for (left, right, expected) in [(1, 2, false), (1, 3, true), (4, 5, false)] {
        owner
            .with_owner_term_ref_pair(external_word(left), external_word(right), |left, right| {
                assert_eq!(left.equivalent_equal(&right).unwrap(), expected);
            })
            .unwrap();
    }
    // The same map pair is first compared as a loose value, then an exact key.
    let left = owner
        .direct_execution_word_for_test(DirectSpace::Young, left_tuple, DirectKind::Boxed)
        .unwrap();
    let right = owner
        .direct_execution_word_for_test(DirectSpace::Young, right_tuple, DirectKind::Boxed)
        .unwrap();
    owner
        .with_owner_term_ref_pair(left, right, |left, right| {
            assert!(!left.equivalent_equal(&right).unwrap());
        })
        .unwrap();
    owner.close();
}

#[test]
fn live_equivalent_equality_does_not_round_small_integers_to_float() {
    let domain = Domain::new();
    let (owner, floats) = direct_float_owner(&domain, &[9_007_199_254_740_992.0]);
    for (integer, expected) in [
        (9_007_199_254_740_992, true),
        (9_007_199_254_740_993, false),
    ] {
        owner
            .with_owner_term_ref_pair(
                ExecutionWord::small(integer).unwrap(),
                floats[0],
                |left, right| {
                    assert_eq!(left.equivalent_equal(&right).unwrap(), expected);
                    assert_eq!(right.equivalent_equal(&left).unwrap(), expected);
                    assert!(!left.exact_equal(&right).unwrap());
                },
            )
            .unwrap();
    }
    owner.close();
}

#[test]
fn live_semantic_source_preserves_numeric_relations_and_hamt_hash_parity() {
    let domain = Domain::new();
    let (numeric_owner, floats) = direct_float_owner(&domain, &[1.0]);
    numeric_owner
        .with_owner_term_ref_pair(
            ExecutionWord::small(1).unwrap(),
            floats[0],
            |integer, float| {
                assert!(!integer.exact_equal(&float).unwrap());
                assert!(integer.equivalent_equal(&float).unwrap());
            },
        )
        .unwrap();
    numeric_owner.close();

    use super::inline_exact::Shape;
    let map = Shape::Map(
        (0..40)
            .map(|key| (Shape::Small(key), Shape::Small(key * 10)))
            .collect(),
    );
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let words = super::inline_map_query::install(&domain, &mut owner, &[map.clone(), map]);
    owner
        .with_owner_term_ref_pair(words[0], words[1], |left, right| {
            assert!(left.exact_equal(&right).unwrap());
            assert!(left.equivalent_equal(&right).unwrap());
            assert_eq!(left.exact_hash().unwrap(), right.exact_hash().unwrap());
        })
        .unwrap();
    owner.close();
}

#[test]
fn synchronous_hash_matches_direct_maps_at_root_and_below_flat_map() {
    use super::inline_exact::Shape;
    let domain = Domain::new();
    let map = Shape::Map(
        (0..40)
            .map(|key| (Shape::Small(key), Shape::Small(key * 10)))
            .collect(),
    );
    let nested = Shape::Map(vec![(Shape::Small(0), map.clone())]);
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let words = super::inline_map_query::install(
        &domain,
        &mut owner,
        &[map.clone(), map, nested.clone(), nested],
    );
    for (left, right) in [(words[0], words[1]), (words[2], words[3])] {
        owner
            .with_owner_term_ref_pair(left, right, |left, right| {
                assert!(left.exact_equal(&right).unwrap());
                assert_eq!(left.exact_hash().unwrap(), right.exact_hash().unwrap());
                assert_eq!(
                    left.exact_hash_with_limit(0),
                    Err(RegionSetTermProjectionRejection::Allocation),
                );
            })
            .unwrap();
    }
    owner.close();
}

#[test]
fn select_val_scalar_exact_comparison_is_allocation_free_and_otp_exact() {
    let domain = Domain::new();
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: {
                let mut young = FreshDirectInput::empty();
                for value in [0.0, -0.0, 1.5] {
                    append_direct_object(&mut young, direct_float_words(value));
                }
                young
            },
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(big_int(ResidentBigIntSign::Positive, &[u64::MAX, 1])),
                Some(big_int(ResidentBigIntSign::Positive, &[u64::MAX, 1])),
                Some(big_int(ResidentBigIntSign::Negative, &[u64::MAX, 1])),
            ]
            .into_boxed_slice(),
            descriptor_capacity: 3,
        },
    )
    .unwrap();

    let floats = [0, 2, 4].map(|index| {
        owner
            .direct_execution_word_for_test(DirectSpace::Young, index, DirectKind::Boxed)
            .unwrap()
    });
    owner
        .with_owner_term_ref_pair(external_word(1), external_word(2), |source, case| {
            arm_semantic_reserve_fault(0);
            assert_eq!(
                source.select_val_exact_scalar_equal(&case).unwrap(),
                Some(true)
            );
            assert!(
                clear_semantic_reserve_fault().0,
                "the scalar comparison must not enter semantic allocation"
            );
        })
        .unwrap();
    owner
        .with_owner_term_ref_pair(external_word(1), external_word(3), |source, case| {
            assert_eq!(
                source.select_val_exact_scalar_equal(&case).unwrap(),
                Some(false)
            );
        })
        .unwrap();
    owner
        .with_owner_term_ref_pair(floats[0], floats[0], |source, case| {
            assert_eq!(
                source.select_val_exact_scalar_equal(&case).unwrap(),
                Some(true)
            );
        })
        .unwrap();
    owner
        .with_owner_term_ref_pair(floats[0], floats[1], |source, case| {
            assert_eq!(
                source.select_val_exact_scalar_equal(&case).unwrap(),
                Some(false),
                "OTP 29 exact equality distinguishes positive and negative zero"
            );
        })
        .unwrap();
    owner
        .with_owner_term_ref_pair(floats[2], floats[2], |source, case| {
            assert_eq!(
                source.select_val_exact_scalar_equal(&case).unwrap(),
                Some(true)
            );
        })
        .unwrap();

    let atom = crate::atom_registry::intern("select_val_atom");
    let other_atom = crate::atom_registry::intern("select_val_other_atom");
    let atom_word = ExecutionWord::atom(atom.index()).unwrap();
    let other_atom_word = ExecutionWord::atom(other_atom.index()).unwrap();
    owner
        .with_owner_term_ref_pair(atom_word, atom_word, |source, case| {
            assert_eq!(
                source.select_val_exact_scalar_equal(&case).unwrap(),
                Some(true)
            );
        })
        .unwrap();
    owner
        .with_owner_term_ref_pair(atom_word, other_atom_word, |source, case| {
            assert_eq!(
                source.select_val_exact_scalar_equal(&case).unwrap(),
                Some(false)
            );
        })
        .unwrap();
    owner
        .with_owner_term_ref_pair(ExecutionWord::nil(), atom_word, |source, case| {
            assert_eq!(
                source.select_val_exact_scalar_equal(&case).unwrap(),
                Some(false)
            );
        })
        .unwrap();
    owner
        .with_owner_term_ref_pair(atom_word, ExecutionWord::nil(), |source, case| {
            assert_eq!(source.select_val_exact_scalar_equal(&case).unwrap(), None);
        })
        .unwrap();
    owner.close();
}

#[test]
fn live_semantic_source_rejects_test_only_retained_flat_map_order() {
    let domain = Domain::new();
    let build_owner = RegionSetOwner::build;
    let owner = build_owner(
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
            descriptor_capacity: 1,
        },
    )
    .unwrap();
    owner
        .with_owner_term_ref(external_word(1), |map| {
            assert_eq!(
                map.exact_hash(),
                Err(RegionSetTermProjectionRejection::OwnerStorageMalformed)
            );
        })
        .unwrap();
    {
        let source = LiveB5Source::open_region_set_detach(&owner).unwrap();
        let reference = owner
            .descriptor_reference_in_source(NonZeroU32::new(1).unwrap(), Some(&source))
            .unwrap();
        assert!(matches!(
            owner.project_descriptor_in_source(reference, Some(&source)),
            Ok(ResidentDescriptorView::FlatMap(_))
        ));
        let wrong_kind = DescriptorReference {
            kind: DescriptorRecordKind::ResidentBigInt,
            ..reference
        };
        assert!(matches!(
            owner.project_descriptor_in_source(wrong_kind, Some(&source)),
            Err(B5ProjectionRejection::RecordKindMismatch { .. })
        ));
        let other = RegionSetOwner::build(&domain.lease, FreshB5Input::empty()).unwrap();
        let other_source = LiveB5Source::open_region_set_detach(&other).unwrap();
        assert!(matches!(
            owner.project_descriptor_in_source(reference, Some(&other_source)),
            Err(B5ProjectionRejection::AllocationExtentMismatch)
        ));
    }
    owner.close();
}

#[test]
fn live_semantic_operation_budget_covers_admitted_resident_families_and_retry() {
    fn canonical_flat_map() -> ResidentDescriptorInput {
        ResidentDescriptorInput::FlatMap(
            ResidentFlatMapDescriptor::new(
                2,
                FlatMapPhysicalOrder::CanonicalAtBuild,
                vec![
                    ExecutionWord::small(1).unwrap(),
                    ExecutionWord::small(2).unwrap(),
                    ExecutionWord::small(10).unwrap(),
                    ExecutionWord::small(20).unwrap(),
                ]
                .into_boxed_slice(),
            )
            .unwrap(),
        )
    }

    let domain = Domain::new();
    let (resource_ref, _, _) = resource_fixture(None);
    let descriptors = vec![
        Some(big_int(ResidentBigIntSign::Negative, &[0x1234, 0x5678])),
        Some(big_int(ResidentBigIntSign::Negative, &[0x1234, 0x5678])),
        Some(reference(&domain, [7, 8, 9])),
        Some(reference(&domain, [7, 8, 9])),
        Some(magic_reference(&domain, [10, 11, 12])),
        Some(magic_reference(&domain, [10, 11, 12])),
        Some(fun(
            &domain,
            vec![nil_word(), nil_word()].into_boxed_slice(),
        )),
        Some(fun(
            &domain,
            vec![nil_word(), nil_word()].into_boxed_slice(),
        )),
        Some(port(&domain, 13)),
        Some(port(&domain, 13)),
        Some(resource(resource_ref.clone())),
        Some(resource(resource_ref)),
        Some(external_pid(&domain, 17, 19)),
        Some(external_pid(&domain, 17, 19)),
        Some(canonical_flat_map()),
        Some(canonical_flat_map()),
    ];
    let resident_count = descriptors.len();
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: {
                let mut young = FreshDirectInput::empty();
                for value in [42.25, 42.25] {
                    append_direct_object(&mut young, direct_float_words(value));
                }
                young
            },
            old: FreshDirectInput::empty(),
            resident_descriptors: descriptors.into_boxed_slice(),
            descriptor_capacity: resident_count,
        },
    )
    .unwrap();
    let mut roots = (1..=resident_count)
        .map(|slot| external_word(u32::try_from(slot).unwrap()))
        .collect::<Vec<_>>();
    roots.extend([0, 2].map(|index| {
        owner
            .direct_execution_word_for_test(DirectSpace::Young, index, DirectKind::Boxed)
            .unwrap()
    }));
    let resident_count = roots.len();
    let pairs = (0..40).map(|key| (key, key * 10)).collect::<Vec<_>>();
    super::map_semantic::append_canonical_direct_map(&mut owner, &domain, &mut roots, &pairs);
    super::map_semantic::append_canonical_direct_map(&mut owner, &domain, &mut roots, &pairs);

    for (left, right) in roots.chunks_exact(2).map(|pair| (pair[0], pair[1])) {
        owner
            .with_owner_term_ref_pair(left, right, |left, right| {
                assert!(left.exact_equal(&right).unwrap());
                assert!(left.equivalent_equal(&right).unwrap());
                assert_eq!(left.exact_hash().unwrap(), right.exact_hash().unwrap());
            })
            .unwrap();
    }

    owner
        .with_owner_term_ref_pair(
            roots[resident_count],
            roots[resident_count + 1],
            |left, right| {
                assert_eq!(
                    left.semantic_equal_with_limit(&right, SemanticEquality::Exact, 0),
                    Err(RegionSetTermProjectionRejection::Allocation)
                );
                assert!(left.exact_equal(&right).unwrap());

                assert_eq!(
                    left.exact_hash_with_limit(0),
                    Err(RegionSetTermProjectionRejection::Allocation)
                );
                let expected = left.exact_hash().unwrap();
                let outer = PreparedSemanticOperation::try_prepare(|_budget| {
                    LiveRegionSemanticSource::new(left.owner, left.word)
                })
                .unwrap();
                assert_eq!(right.exact_hash().unwrap(), expected);
                assert_eq!(
                    semantic_hash_prepared_operation(&outer).unwrap().0,
                    expected
                );

                arm_semantic_reserve_fault(0);
                assert_eq!(
                    left.exact_hash(),
                    Err(RegionSetTermProjectionRejection::Allocation)
                );
                assert!(!clear_semantic_reserve_fault().0);
                assert_eq!(left.exact_hash().unwrap(), expected);
            },
        )
        .unwrap();
    owner.close();
}

#[test]
fn live_semantic_operation_preserves_binary_dag_and_cycle_laws() {
    let domain = Domain::new();
    let mut binary_words = FreshDirectInput::empty();
    let first_binary = append_direct_object(
        &mut binary_words,
        leased_binary_words(
            ObjectKind::BitBinary,
            3,
            515,
            1,
            DescriptorSlotGeneration::INITIAL,
        ),
    );
    let second_binary = append_direct_object(
        &mut binary_words,
        leased_binary_words(
            ObjectKind::BitBinary,
            3,
            515,
            1,
            DescriptorSlotGeneration::INITIAL,
        ),
    );
    let binary_owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: binary_words,
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![Some(binary_lease(
                BinaryLeaseGeneration::Young,
                Arc::from(vec![0xa5; 1024]),
            ))]
            .into_boxed_slice(),
            descriptor_capacity: 1,
        },
    )
    .unwrap();
    let first_binary = binary_owner
        .direct_execution_word_for_test(DirectSpace::Young, first_binary, DirectKind::Boxed)
        .unwrap();
    let second_binary = binary_owner
        .direct_execution_word_for_test(DirectSpace::Young, second_binary, DirectKind::Boxed)
        .unwrap();
    binary_owner
        .with_owner_term_ref_pair(first_binary, second_binary, |left, right| {
            assert!(left.exact_equal(&right).unwrap());
            assert_eq!(left.exact_hash().unwrap(), right.exact_hash().unwrap());
        })
        .unwrap();
    binary_owner.close();

    let mut dag_words = direct_input(2, DirectStartShape::Cons);
    let left_tuple = append_direct_object(
        &mut dag_words,
        [
            ObjectStorageWord::header(ObjectKind::Tuple, 2).unwrap(),
            ObjectStorageWord::execution(nil_word()),
            ObjectStorageWord::execution(nil_word()),
        ],
    );
    let right_tuple = append_direct_object(
        &mut dag_words,
        [
            ObjectStorageWord::header(ObjectKind::Tuple, 2).unwrap(),
            ObjectStorageWord::execution(nil_word()),
            ObjectStorageWord::execution(nil_word()),
        ],
    );
    let mut dag_owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: dag_words,
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            descriptor_capacity: 0,
        },
    )
    .unwrap();
    let shared = dag_owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Cons)
        .unwrap();
    for tuple in [left_tuple, right_tuple] {
        dag_owner
            .overwrite_direct_execution_for_test(DirectSpace::Young, tuple + 1, shared)
            .unwrap();
        dag_owner
            .overwrite_direct_execution_for_test(DirectSpace::Young, tuple + 2, shared)
            .unwrap();
    }
    let left_tuple = dag_owner
        .direct_execution_word_for_test(DirectSpace::Young, left_tuple, DirectKind::Boxed)
        .unwrap();
    let right_tuple = dag_owner
        .direct_execution_word_for_test(DirectSpace::Young, right_tuple, DirectKind::Boxed)
        .unwrap();
    dag_owner
        .with_owner_term_ref_pair(left_tuple, right_tuple, |left, right| {
            assert!(left.exact_equal(&right).unwrap());
            assert_eq!(left.exact_hash().unwrap(), right.exact_hash().unwrap());
        })
        .unwrap();
    dag_owner.close();

    let mut cycle_owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: direct_input(2, DirectStartShape::Cons),
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            descriptor_capacity: 0,
        },
    )
    .unwrap();
    let cycle = cycle_owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Cons)
        .unwrap();
    cycle_owner
        .overwrite_direct_execution_for_test(DirectSpace::Young, 0, cycle)
        .unwrap();
    cycle_owner
        .with_owner_term_ref(cycle, |cycle| {
            assert_eq!(
                cycle.exact_hash(),
                Err(RegionSetTermProjectionRejection::OwnerStorageMalformed)
            );
            assert_eq!(
                cycle.semantic_equal_with_limit(
                    &cycle,
                    SemanticEquality::Exact,
                    MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES,
                ),
                Err(RegionSetTermProjectionRejection::OwnerStorageMalformed)
            );
        })
        .unwrap();
    // Exercise the shared kernel directly: scalar-headed tails have no
    // per-cell memo rows, but a malformed tail must still terminate.
    cycle_owner
        .overwrite_direct_execution_for_test(
            DirectSpace::Young,
            0,
            ExecutionWord::small(1).unwrap(),
        )
        .unwrap();
    cycle_owner
        .overwrite_direct_execution_for_test(DirectSpace::Young, 1, cycle)
        .unwrap();
    cycle_owner
        .with_owner_term_ref(cycle, |cycle| {
            for relation in [SemanticEquality::Exact, SemanticEquality::Equivalent] {
                assert_eq!(
                    cycle.semantic_equal_with_limit(
                        &cycle,
                        relation,
                        MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES,
                    ),
                    Err(RegionSetTermProjectionRejection::OwnerStorageMalformed)
                );
            }
        })
        .unwrap();
    cycle_owner.close();
}

#[test]
fn live_equality_rejects_scalar_tail_cycles_with_unequal_periods() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: direct_input(10, DirectStartShape::Cons),
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            descriptor_capacity: 0,
        },
    )
    .unwrap();
    let cells: Vec<_> = (0..10)
        .step_by(2)
        .map(|offset| {
            owner
                .direct_execution_word_for_test(DirectSpace::Young, offset, DirectKind::Cons)
                .unwrap()
        })
        .collect();
    // Separate periods must terminate on either source's repeated object,
    // without waiting for the pair's common period.
    for (index, next) in [1, 0, 3, 4, 2].into_iter().enumerate() {
        owner
            .overwrite_direct_execution_for_test(
                DirectSpace::Young,
                index * 2,
                ExecutionWord::small(1).unwrap(),
            )
            .unwrap();
        owner
            .overwrite_direct_execution_for_test(DirectSpace::Young, index * 2 + 1, cells[next])
            .unwrap();
    }
    owner
        .with_owner_term_ref_pair(cells[0], cells[2], |left, right| {
            for relation in [SemanticEquality::Exact, SemanticEquality::Equivalent] {
                for (left, right) in [(&left, &right), (&right, &left)] {
                    assert_eq!(
                        left.semantic_equal_with_limit(
                            right,
                            relation,
                            MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES,
                        ),
                        Err(RegionSetTermProjectionRejection::OwnerStorageMalformed)
                    );
                }
            }
        })
        .unwrap();
    owner.close();
}

/// A flat map may hold more atom keys than the fixed scratch used to order
/// them, and every canonical pair still resolves to one physical pair.
#[test]
fn a_flat_map_with_many_atom_keys_orders_all_of_them() {
    const PAIRS: usize = 40;
    let names: Vec<String> = (0..PAIRS)
        .map(|index| format!("flat_wide_{index:02}"))
        .collect();
    // Physical order is the reverse of name order, so canonical order must
    // read the pairs back from the end.
    let children: Vec<ExecutionWord> = names
        .iter()
        .rev()
        .flat_map(|name| {
            [
                ExecutionWord::atom(atom_registry::intern(name).index()).unwrap(),
                ExecutionWord::small(1).unwrap(),
            ]
        })
        .collect();
    let map = ResidentFlatMapDescriptor::new(
        PAIRS,
        FlatMapPhysicalOrder::CanonicalAtBuild,
        children.into_boxed_slice(),
    )
    .unwrap();
    for canonical in 0..PAIRS {
        let physical = LiveRegionSemanticSource::flat_map_physical_pair(&map, canonical).unwrap();
        assert_eq!(physical, PAIRS - 1 - canonical, "pair {canonical}");
    }
}

#[test]
fn etf_list_reader_projects_literal_area_cells_and_improper_tail() {
    let domain = Domain::new();
    let literal = EtfTerm::List {
        elements: vec![EtfTerm::SmallInteger(42), EtfTerm::Integer(256)],
        tail: Box::new(EtfTerm::SmallInteger(9)),
    };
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
    let commit = owner
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([]),
            prepare_module_literal_batch(&cohort, &[0], &domain.lease),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    owner
        .with_owner_term_ref(commit.exported_roots[0], |term| {
            term.with_etf_encode_reader(|reader, source| {
                let (_, tail, byte) = reader.etf_encode_list_cell(&source, true).unwrap().unwrap();
                assert_eq!(byte, Some(42));
                let (_, end, byte) = reader.etf_encode_list_cell(&tail, true).unwrap().unwrap();
                assert_eq!(byte, None);
                assert!(reader.etf_encode_list_cell(&tail, false).unwrap().is_some());
                assert!(reader.etf_encode_list_cell(&end, false).unwrap().is_none());
                assert_eq!(
                    reader.etf_encode_class(&end).unwrap(),
                    LexicalTermClass::Integer
                );
            })
            .unwrap()
        })
        .unwrap();
    owner.close();
}
