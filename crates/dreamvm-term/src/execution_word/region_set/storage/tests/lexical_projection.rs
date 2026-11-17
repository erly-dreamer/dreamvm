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
        owner.with_owner_term_read_loan(|reader| {
            assert_eq!(reader.classify_word(*root), Ok(*expected), "{value:?}");
        });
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
    let mut young = FreshDirectInput::empty();
    let float_idx = append_direct_object(&mut young, direct_float_words(-0.0));
    let big1_idx = append_direct_object(
        &mut young,
        direct_bigint_words(
            ResidentBigIntSign::Positive,
            &[0x8000_0000_0000_0001, 0x0010_0000_0000_0000],
        ),
    );
    let big2_idx = append_direct_object(
        &mut young,
        direct_bigint_words(ResidentBigIntSign::Positive, &overflow_limbs),
    );
    let big3_idx = append_direct_object(
        &mut young,
        direct_bigint_words(ResidentBigIntSign::Negative, &[0, 1]),
    );
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young,
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![Some(fun(&domain, Box::new([]))), Some(external_fun(9))]
                .into_boxed_slice(),
            descriptor_capacity: 2,
        },
    )
    .unwrap();

    let float_root = owner
        .direct_execution_word_for_test(DirectSpace::Young, float_idx, DirectKind::Boxed)
        .unwrap();
    let big1_root = owner
        .direct_execution_word_for_test(DirectSpace::Young, big1_idx, DirectKind::Boxed)
        .unwrap();
    let big2_root = owner
        .direct_execution_word_for_test(DirectSpace::Young, big2_idx, DirectKind::Boxed)
        .unwrap();
    let big3_root = owner
        .direct_execution_word_for_test(DirectSpace::Young, big3_idx, DirectKind::Boxed)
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
        .with_term_ref(&domain.lease, big1_root, |term| {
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
        .with_term_ref(&domain.lease, big2_root, |term| {
            assert_eq!(term.fconv_f64().unwrap(), LexicalFconvF64::Badarith);
        })
        .unwrap();
    owner
        .with_term_ref(&domain.lease, big3_root, |term| {
            assert_eq!(
                term.function_arity_argument().unwrap(),
                LexicalFunctionArityArgument::Invalid
            );
        })
        .unwrap();
    owner
        .with_term_ref(&domain.lease, external_word(1), |term| {
            assert_eq!(term.callable_arity().unwrap(), Some(2));
            assert_eq!(term.exact_f64().unwrap(), None);
        })
        .unwrap();
    owner
        .with_term_ref(&domain.lease, external_word(2), |term| {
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
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let small = builder.small(1)?;
        let float = builder.float(1.0)?;
        let budget = || {
            CanonicalMapBuildBudget::new(
                1,
                8,
                1_000_000,
                MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES,
            )
        };
        let first = builder.canonical_map(&[(small, small)], budget())?;
        let second = builder.canonical_map(&[(float, float)], budget())?;
        let third = builder.canonical_map(&[(small, float)], budget())?;
        let fourth = builder.canonical_map(&[(first, small)], budget())?;
        let fifth = builder.canonical_map(&[(third, small)], budget())?;
        let left = builder.tuple(&[first, fourth])?;
        let right = builder.tuple(&[third, fifth])?;
        let result = builder.tuple(&[first, second, third, fourth, fifth, left, right])?;
        builder.select_result(result)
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
    let maps = owner
        .with_owner_term_ref(built.exported_root, |term| {
            (0..7)
                .map(|index| term.tuple_element_word(index).unwrap().unwrap())
                .collect::<Vec<_>>()
        })
        .unwrap();
    for (left, right, expected) in [(0, 1, false), (0, 2, true), (3, 4, false)] {
        owner
            .with_owner_term_ref_pair(maps[left], maps[right], |left, right| {
                assert_eq!(left.equivalent_equal(&right).unwrap(), expected);
            })
            .unwrap();
    }
    // Compare the same map pair as a loose value and then as an exact key.
    let (left, right) = (maps[5], maps[6]);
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
    let mut young = FreshDirectInput::empty();
    let float_indices =
        [0.0, -0.0, 1.5].map(|value| append_direct_object(&mut young, direct_float_words(value)));
    let big_indices = [
        (ResidentBigIntSign::Positive, &[u64::MAX, 1][..]),
        (ResidentBigIntSign::Positive, &[u64::MAX, 1][..]),
        (ResidentBigIntSign::Negative, &[u64::MAX, 1][..]),
    ]
    .map(|(sign, limbs)| append_direct_object(&mut young, direct_bigint_words(sign, limbs)));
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

    let floats = float_indices.map(|index| {
        owner
            .direct_execution_word_for_test(DirectSpace::Young, index, DirectKind::Boxed)
            .unwrap()
    });
    let bigs = big_indices.map(|index| {
        owner
            .direct_execution_word_for_test(DirectSpace::Young, index, DirectKind::Boxed)
            .unwrap()
    });
    owner
        .with_owner_term_ref_pair(bigs[0], bigs[1], |source, case| {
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
        .with_owner_term_ref_pair(bigs[0], bigs[2], |source, case| {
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
fn live_semantic_source_rejects_malformed_map_and_descriptor_mismatch() {
    let domain = Domain::new();
    let (mut owner, map) = canonical_map_owner(
        &domain,
        &[ExecutionWord::small(1).unwrap(), ExecutionWord::nil()],
    );
    let DecodedExecutionWord::Direct(reference) = map.decode().unwrap() else {
        panic!("the small map is direct");
    };
    let (space, start, _) = LiveB5Source::open(&owner)
        .unwrap()
        .direct_coordinate(reference, RelocationWordLocation::Root(0))
        .unwrap();
    owner.core.as_mut().unwrap().direct_mut(space).words[start + 1] =
        ObjectStorageWord::from_raw(u64::MAX);
    owner.with_owner_term_read_loan(|reader| {
        assert_eq!(
            reader.classify_word(map),
            Err(RegionSetTermProjectionRejection::OwnerStorageMalformed)
        );
        assert!(reader.classify_word(ExecutionWord::non_value()).is_err());
        assert!(reader.classify_word(external_word(9999)).is_err());
    });
    owner
        .with_owner_term_ref(map, |map| {
            assert_eq!(
                map.exact_hash(),
                Err(RegionSetTermProjectionRejection::OwnerStorageMalformed)
            );
        })
        .unwrap();
    let descriptor_owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    {
        let source = LiveB5Source::open_region_set_detach(&descriptor_owner).unwrap();
        let reference = descriptor_owner
            .descriptor_reference_in_source(NonZeroU32::new(1).unwrap(), Some(&source))
            .unwrap();
        assert!(matches!(
            descriptor_owner.project_descriptor_in_source(reference, Some(&source)),
            Ok(ResidentDescriptorView::NativeRecord(_))
        ));
        let wrong_kind = DescriptorReference {
            kind: DescriptorRecordKind::ResidentPort,
            ..reference
        };
        assert!(matches!(
            descriptor_owner.project_descriptor_in_source(wrong_kind, Some(&source)),
            Err(B5ProjectionRejection::RecordKindMismatch { .. })
        ));
        let other = RegionSetOwner::build(&domain.lease, FreshB5Input::empty()).unwrap();
        let other_source = LiveB5Source::open_region_set_detach(&other).unwrap();
        assert!(matches!(
            descriptor_owner.project_descriptor_in_source(reference, Some(&other_source)),
            Err(B5ProjectionRejection::AllocationExtentMismatch)
        ));
    }
    descriptor_owner.close();
    owner.close();
}

#[test]
fn live_semantic_operation_budget_covers_admitted_resident_families_and_retry() {
    let domain = Domain::new();
    let (resource_ref, _, _) = resource_fixture(None);
    let descriptors = vec![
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
    ];
    let resident_count = descriptors.len();
    let mut young = FreshDirectInput::empty();
    let float_indices =
        [42.25, 42.25].map(|value| append_direct_object(&mut young, direct_float_words(value)));
    let big_indices = [0, 1].map(|_| {
        append_direct_object(
            &mut young,
            direct_bigint_words(ResidentBigIntSign::Negative, &[0x1234, 0x5678]),
        )
    });
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young,
            old: FreshDirectInput::empty(),
            resident_descriptors: descriptors.into_boxed_slice(),
            descriptor_capacity: resident_count,
        },
    )
    .unwrap();
    let mut roots = (1..=resident_count)
        .map(|slot| external_word(u32::try_from(slot).unwrap()))
        .collect::<Vec<_>>();
    roots.extend(float_indices.map(|index| {
        owner
            .direct_execution_word_for_test(DirectSpace::Young, index, DirectKind::Boxed)
            .unwrap()
    }));
    roots.extend(big_indices.map(|index| {
        owner
            .direct_execution_word_for_test(DirectSpace::Young, index, DirectKind::Boxed)
            .unwrap()
    }));
    for _ in 0..2 {
        let map = append_canonical_map_fields(
            &mut owner,
            &domain,
            &mut roots,
            &[
                ExecutionWord::small(1).unwrap(),
                ExecutionWord::small(2).unwrap(),
                ExecutionWord::small(10).unwrap(),
                ExecutionWord::small(20).unwrap(),
            ],
        );
        roots.push(map);
    }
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
    let domain = Domain::new();
    let (owner, roots, _version) =
        physically_flat_literal_maps(&domain, std::slice::from_ref(&children));
    let source = LiveRegionSemanticSource::new(&owner, roots[0]).unwrap();
    let SemanticValue::Object(LiveSemanticObject::Resident(map)) = source.root_value().unwrap()
    else {
        panic!("the literal retains its physical Flat allocation");
    };
    for canonical in 0..PAIRS {
        assert_eq!(
            source.resident_field_word(map, canonical).unwrap(),
            children[(PAIRS - 1 - canonical) * 2],
            "pair {canonical}"
        );
    }
    drop(source);
    owner.close();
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

#[test]
fn compact_unary_and_list_visitors_preserve_point_read_laws() {
    assert!(size_of::<RegionSetTermReadStep<'_>>() <= 16);
    for literal in [false, true] {
        for proper in [false, true] {
            let domain = Domain::new();
            let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
            let root = if literal {
                let value = EtfTerm::Tuple(vec![EtfTerm::List {
                    elements: vec![EtfTerm::SmallInteger(42), EtfTerm::Integer(256)],
                    tail: Box::new(if proper {
                        EtfTerm::Nil
                    } else {
                        EtfTerm::SmallInteger(9)
                    }),
                }]);
                let cohort = domain
                    .lease
                    .activate_module_literal_image(
                        &[ModuleLiteralInput::etf(&value)],
                        module_literal_activation_identity(),
                        |atom| {
                            Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom))
                        },
                    )
                    .unwrap();
                cohort.enable_literal_area_admission_for_test();
                owner
                    .install_prepared_same_vm_module_literal_batch(
                        &domain.lease,
                        Box::new([]),
                        prepare_module_literal_batch(&cohort, &[0], &domain.lease),
                        RegionSetFragmentInstallVHeapBase::default(),
                    )
                    .unwrap()
                    .exported_roots[0]
            } else {
                let plan = PreparedTermBuildPlan::build(0, |builder, _| {
                    let tail = if proper {
                        builder.nil()?
                    } else {
                        builder.small(9)?
                    };
                    let second = builder.small(256)?;
                    let first = builder.small(42)?;
                    let tail = builder.cons(second, tail)?;
                    let list = builder.cons(first, tail)?;
                    let root = builder.tuple(&[list])?;
                    builder.select_result(root)
                })
                .unwrap()
                .prepare_same_vm_process_term_build(
                    |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                    TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                )
                .unwrap();
                owner
                    .install_prepared_term_build(
                        &domain.lease,
                        Box::new([]),
                        RegionSetFragmentInstallVHeapBase::default(),
                        plan,
                    )
                    .unwrap()
                    .exported_root
            };
            owner
                .with_owner_term_ref(root, |term| {
                    term.with_etf_encode_reader(|reader, encoded_root| {
                        let source = reader.source.get().unwrap();
                        let pinned = source.domain_pinned;
                        let RegionSetTermReadStep::UnaryTuple(list) =
                            reader.read_step(&encoded_root).unwrap()
                        else {
                            panic!("one tuple projection includes its original list child")
                        };
                        let expected = reader
                            .etf_encode_tuple_child_fast(&encoded_root, 0)
                            .unwrap();
                        assert!(reader.etf_encode_same_word(&list, &expected));
                        let mut point_heads = Vec::new();
                        let mut tail = list.try_clone().unwrap();
                        while let Some((head, next, _)) =
                            reader.etf_encode_list_cell(&tail, false).unwrap()
                        {
                            point_heads.push(head);
                            tail = next;
                        }
                        let mut seen = 0;
                        assert_eq!(
                            reader
                                .etf_encode_visit_list_cells(&list, |head| {
                                    assert!(reader.etf_encode_same_word(&head, &point_heads[seen]));
                                    seen += 1;
                                    true
                                })
                                .unwrap(),
                            proper
                        );
                        assert_eq!(seen, 2);
                        let mut stopped = 0;
                        assert!(
                            !reader
                                .etf_encode_visit_list_cells(&list, |_| {
                                    stopped += 1;
                                    false
                                })
                                .unwrap()
                        );
                        assert_eq!(stopped, 1);
                        assert!(core::ptr::eq(reader.source.get().unwrap(), source));
                        assert_eq!(reader.source.get().unwrap().domain_pinned, pinned);
                        let bad = RegionSetEtfEncodeValue::resident(ExecutionWord::non_value());
                        assert!(
                            reader
                                .etf_encode_visit_list_cells(&bad, |_| panic!("invalid root"))
                                .is_err()
                        );
                        if let DecodedExecutionWord::Direct(reference) = root.decode().unwrap() {
                            let (space, start, _) = source
                                .direct_coordinate(reference, RelocationWordLocation::Root(0))
                                .unwrap();
                            let bad = ExecutionWord::direct(
                                source.core.direct(space).pointer(start + 1).unwrap(),
                                DirectKind::Cons,
                            )
                            .unwrap();
                            assert!(
                                reader
                                    .etf_encode_visit_list_cells(
                                        &RegionSetEtfEncodeValue::resident(bad),
                                        |_| panic!("interior is not a cons")
                                    )
                                    .is_err()
                            );
                        }
                    })
                    .unwrap();
                })
                .unwrap();
            owner.close();
        }
    }
}

#[test]
fn list_visitor_rechecks_an_unpinned_domain_between_cells() {
    let vm = VmIdentityDomain::new();
    let runtime = VmIdentityRuntimeOwner::new(vm);
    let (domain_owner, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut owner = RegionSetOwner::build_empty(&lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let nil = builder.nil()?;
        let value = builder.small(42)?;
        let tail = builder.cons(value, nil)?;
        let root = builder.cons(value, tail)?;
        builder.select_result(root)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let root = owner
        .install_prepared_term_build(
            &lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap()
        .exported_root;
    let mut control = Some((domain_owner, lease));
    {
        let source = LiveB5Source::open_region_set_detach(&owner).unwrap();
        assert!(!source.domain_pinned);
        let term = RegionSetTermRef {
            owner: &owner,
            word: root,
            source: Some(&source),
            _thread_bound: PhantomData,
        };
        term.with_etf_encode_reader(|reader, root| {
            let mut seen = 0;
            let result = reader.etf_encode_visit_list_cells(&root, |_| {
                seen += 1;
                drop(control.take());
                true
            });
            assert!(result.is_err());
            assert_eq!(seen, 1);
            assert!(!reader.source.get().unwrap().domain_pinned);
        })
        .unwrap();
    }
    owner.close();
}

#[test]
fn read_loan_reuses_open_source_for_immediate_children() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let small = builder.small(42)?;
        let tuple = builder.tuple(&[small])?;
        builder.select_result(tuple)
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
    owner.with_owner_term_read_loan(|reader| {
        reader
            .with_term_ref(ExecutionWord::nil(), |term| {
                assert!(
                    term.source.is_none(),
                    "immediates alone keep source admission lazy"
                );
            })
            .unwrap();
        reader
            .with_term_ref(built.exported_root, |term| {
                assert!(
                    term.source.is_some(),
                    "a real compound opens the original source"
                );
            })
            .unwrap();
        let source = reader.source.get().unwrap();
        for word in [
            ExecutionWord::small(42).unwrap(),
            ExecutionWord::nil(),
            ExecutionWord::empty_tuple(),
        ] {
            reader
                .with_term_ref(word, |term| {
                    assert!(
                        term.source
                            .is_some_and(|joined| core::ptr::eq(joined, source)),
                        "children reuse the already open immutable source"
                    );
                    assert!(term.class().is_ok());
                })
                .unwrap();
        }
        assert!(
            reader
                .with_term_ref(ExecutionWord::non_value(), |_| ())
                .is_err()
        );
    });
    owner.close();
}

#[test]
fn etf_encode_reader_inherits_pinned_source_without_inferring_absent_pin() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let small = builder.small(42)?;
        let tuple = builder.tuple(&[small])?;
        builder.select_result(tuple)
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

    // Pinned caller source (`domain_pinned: true`) is inherited directly by
    // `with_etf_encode_reader` along with its qualified core, instead of
    // opening a fresh unpinned `LiveB5Source`.
    let core = owner.live_header().unwrap();
    let pinned_source = LiveB5Source::from_qualified_core(core);
    for word in [ExecutionWord::nil(), built.exported_root] {
        let term = RegionSetTermRef {
            owner: &owner,
            word,
            source: Some(&pinned_source),
            _thread_bound: PhantomData,
        };
        term.with_etf_encode_reader(|reader, encoded| {
            let borrowed = reader
                .source
                .get()
                .expect("pinned caller source should be inherited");
            assert!(borrowed.domain_pinned);
            assert!(core::ptr::eq(borrowed.core, pinned_source.core));
            assert!(reader.qualified_core.is_some());
            assert!(reader.etf_encode_identity_domain().is_ok());
            assert!(reader.etf_encode_step(&encoded).is_ok());
        })
        .unwrap();
    }

    // Immediate loan with `source: None` keeps admission lazy and never infers
    // a segment geometry or domain pin.
    owner.with_owner_term_read_loan(|loan| {
        loan.with_term_ref(ExecutionWord::nil(), |term| {
            assert!(term.source.is_none());
            term.with_etf_encode_reader(|reader, encoded| {
                assert!(reader.source.get().is_none());
                assert!(reader.qualified_core.is_none());
                assert!(matches!(
                    reader.etf_encode_step(&encoded).unwrap(),
                    RegionSetEtfEncodeStep::Nil
                ));
            })
            .unwrap();
        })
        .unwrap();
    });
    owner.close();
}

#[test]
fn etf_encode_step_tuple_list_and_aligned_binary_fast_paths_preserve_laws() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let atom = Atom::from_utf8(b"fast_atom").unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let small = builder.small(65)?;
        let non_byte = builder.small(300)?;
        let tail = builder.nil()?;
        let atom_node = builder.atom(atom)?;
        let float_node = builder.float(3.5)?;
        let inline_bin = builder.binary(OwnedBinaryBytes::from_vec(b"hello".to_vec()))?;
        let leased_bin = builder.binary(OwnedBinaryBytes::from_vec(vec![0xAB; 128]))?;
        let unaligned_bits =
            builder.bitstring(OwnedBitstringBytes::try_from_vec(vec![0b1010_1000], 5).unwrap())?;
        let proper = builder.cons(small, tail)?;
        let non_byte_list = builder.cons(non_byte, tail)?;
        let empty = builder.tuple(&[])?;
        let tuple = builder.tuple(&[
            small,
            atom_node,
            float_node,
            inline_bin,
            leased_bin,
            unaligned_bits,
            proper,
            non_byte_list,
            empty,
        ])?;
        builder.select_result(tuple)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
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

    owner
        .with_owner_term_ref(built.exported_root, |term| {
            term.with_etf_encode_reader(|reader, root| {
                assert!(matches!(
                    reader.etf_encode_step(&root).unwrap(),
                    RegionSetEtfEncodeStep::Tuple { arity: 9 }
                ));
                assert!(reader.etf_encode_tuple_child_fast(&root, 9).is_err());

                let small = reader.etf_encode_tuple_child_fast(&root, 0).unwrap();
                assert!(matches!(
                    reader.etf_encode_step(&small).unwrap(),
                    RegionSetEtfEncodeStep::Small(65)
                ));
                let atom_val = reader.etf_encode_tuple_child_fast(&root, 1).unwrap();
                match reader.etf_encode_step(&atom_val).unwrap() {
                    RegionSetEtfEncodeStep::Atom(a) => assert_eq!(a.as_str(), "fast_atom"),
                    _ => panic!("expected atom step"),
                }
                let float_val = reader.etf_encode_tuple_child_fast(&root, 2).unwrap();
                match reader.etf_encode_step(&float_val).unwrap() {
                    RegionSetEtfEncodeStep::Float(f) => assert_eq!(f, 3.5),
                    _ => panic!("expected float step"),
                }
                let inline_val = reader.etf_encode_tuple_child_fast(&root, 3).unwrap();
                assert!(matches!(
                    reader.etf_encode_step(&inline_val).unwrap(),
                    RegionSetEtfEncodeStep::Binary { bit_len: 40 }
                ));
                let mut copied = Vec::new();
                assert!(
                    reader
                        .with_etf_encode_aligned_binary_bytes(&inline_val, |bytes| {
                            copied.extend_from_slice(bytes);
                        })
                        .unwrap()
                        .is_some()
                );
                assert_eq!(copied, b"hello");

                let leased_val = reader.etf_encode_tuple_child_fast(&root, 4).unwrap();
                copied.clear();
                assert!(
                    reader
                        .with_etf_encode_aligned_binary_bytes(&leased_val, |bytes| {
                            copied.extend_from_slice(bytes);
                        })
                        .unwrap()
                        .is_some()
                );
                assert_eq!(copied, vec![0xAB; 128]);

                let bits_val = reader.etf_encode_tuple_child_fast(&root, 5).unwrap();
                assert!(matches!(
                    reader.etf_encode_step(&bits_val).unwrap(),
                    RegionSetEtfEncodeStep::Binary { bit_len: 5 }
                ));
                assert!(
                    reader
                        .with_etf_encode_aligned_binary_bytes(&bits_val, |_| ())
                        .unwrap()
                        .is_none()
                );

                let proper_list = reader.etf_encode_tuple_child_fast(&root, 6).unwrap();
                let (h, t, b) = reader
                    .etf_encode_list_cell(&proper_list, true)
                    .unwrap()
                    .unwrap();
                assert_eq!(b, Some(65));
                assert!(matches!(
                    reader.etf_encode_step(&h).unwrap(),
                    RegionSetEtfEncodeStep::Small(65)
                ));
                assert!(matches!(
                    reader.etf_encode_step(&t).unwrap(),
                    RegionSetEtfEncodeStep::Nil
                ));

                let non_byte_list = reader.etf_encode_tuple_child_fast(&root, 7).unwrap();
                let (_, _, b2) = reader
                    .etf_encode_list_cell(&non_byte_list, true)
                    .unwrap()
                    .unwrap();
                assert_eq!(b2, None);

                let empty_tuple = reader.etf_encode_tuple_child_fast(&root, 8).unwrap();
                assert!(matches!(
                    reader.etf_encode_step(&empty_tuple).unwrap(),
                    RegionSetEtfEncodeStep::Tuple { arity: 0 }
                ));
                assert!(reader.etf_encode_tuple_child_fast(&empty_tuple, 0).is_err());

                let non_val = RegionSetEtfEncodeValue::resident(ExecutionWord::non_value());
                assert!(reader.etf_encode_step(&non_val).is_err());
                assert!(reader.etf_encode_list_cell(&non_val, false).is_err());
                assert!(
                    reader
                        .with_etf_encode_aligned_binary_bytes(&non_val, |_| ())
                        .is_err()
                );
            })
            .unwrap();
        })
        .unwrap();
    owner.close();
}

#[test]
fn literal_area_reads_borrow_backing_across_scalar_and_compound_projections() {
    let domain = Domain::new();
    let literal = EtfTerm::Tuple(vec![
        EtfTerm::List {
            elements: vec![EtfTerm::SmallInteger(42), EtfTerm::Atom(Atom::known("ok"))],
            tail: Box::new(EtfTerm::Nil),
        },
        EtfTerm::Binary(vec![0x5a; 200]),
        EtfTerm::Float(erly_etf::EtfFloat::try_from(1.25).unwrap()),
        EtfTerm::Binary(vec![0x73; 3]),
    ]);
    let cohort = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&literal)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    cohort.enable_literal_area_admission_for_test();
    let area = cohort.resident_literal_area().unwrap();
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput {
                capacity: 128,
                ..FreshDirectInput::empty()
            },
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            descriptor_capacity: 4,
        },
    )
    .unwrap();
    let commit = owner
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([]),
            prepare_module_literal_batch(&cohort, &[0], &domain.lease),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let root = commit.exported_roots[0];
    let strong_count = area.backing_strong_count();
    let mut state = RegionSetSegmentState::default();
    let segment = owner.open_segment(&mut state);
    segment
        .with_term_ref(root, |term| {
            assert_eq!(term.class(), Ok(LexicalTermClass::Tuple { arity: 4 }));
            term.with_tuple(|tuple| {
                assert_eq!(tuple.arity(), 4);
                assert_eq!(area.backing_strong_count(), strong_count);
            })
            .unwrap()
            .unwrap();
            term.with_tuple_element(0, |list| {
                assert_eq!(list.class(), Ok(LexicalTermClass::ListCell));
                let (head, tail) = segment.cons_fields(list.word).unwrap().unwrap();
                assert_eq!(head, ExecutionWord::small(42).unwrap());
                let (atom, nil) = segment.cons_fields(tail).unwrap().unwrap();
                assert_eq!(nil, ExecutionWord::nil());
                segment
                    .with_term_ref(atom, |atom| assert!(atom.atom_name_is("ok").unwrap()))
                    .unwrap();
                assert_eq!(list.cons_words().unwrap(), Some((head, tail)));
                let mut seen = 0;
                list.visit_list(8, |_| {
                    seen += 1;
                    true
                })
                .unwrap();
                assert_eq!(seen, 2);
                assert_eq!(area.backing_strong_count(), strong_count);
            })
            .unwrap()
            .unwrap();
            for (index, expected) in [(1, vec![0x5a; 200]), (3, vec![0x73; 3])] {
                term.with_tuple_element(index, |binary| {
                    assert_eq!(
                        binary.class(),
                        Ok(LexicalTermClass::Binary {
                            bit_len: expected.len() as u64 * 8
                        })
                    );
                    binary
                        .with_binary_bytes(|bytes| {
                            assert_eq!(bytes, expected);
                            assert_eq!(area.backing_strong_count(), strong_count);
                        })
                        .unwrap()
                        .unwrap();
                })
                .unwrap()
                .unwrap();
            }
            term.with_tuple_element(2, |float| {
                assert_eq!(float.class(), Ok(LexicalTermClass::Float));
                assert_eq!(float.exact_f64().unwrap(), Some(1.25));
                assert_eq!(area.backing_strong_count(), strong_count);
            })
            .unwrap()
            .unwrap();
        })
        .unwrap();
}

#[test]
fn literal_area_reverse_preserves_proper_heads_and_refuses_improper_tail() {
    let domain = Domain::new();
    let lists = [EtfTerm::Nil, EtfTerm::SmallInteger(99)].map(|tail| EtfTerm::List {
        elements: (1..=8).map(EtfTerm::SmallInteger).collect(),
        tail: Box::new(tail),
    });
    let cohort = domain
        .lease
        .activate_module_literal_image(
            &lists
                .iter()
                .map(ModuleLiteralInput::etf)
                .collect::<Vec<_>>(),
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    cohort.enable_literal_area_admission_for_test();
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput {
                capacity: 128,
                ..FreshDirectInput::empty()
            },
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            descriptor_capacity: 4,
        },
    )
    .unwrap();
    let commit = owner
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([]),
            prepare_module_literal_batch(&cohort, &[0, 1], &domain.lease),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let tail = ExecutionWord::small(77).unwrap();
    let before = owner_projection_state(&owner);
    assert_eq!(
        direct_fast_ops::try_alloc_reverse_list_in_owner(
            &mut owner,
            commit.exported_roots[1],
            tail,
            39
        )
        .unwrap(),
        None
    );
    assert_eq!(owner_projection_state(&owner), before);
    assert_eq!(
        direct_fast_ops::try_alloc_reverse_list_in_owner(
            &mut owner,
            commit.exported_roots[0],
            tail,
            7
        )
        .unwrap(),
        None
    );
    assert_eq!(owner_projection_state(&owner), before);
    let (mut result, words) = direct_fast_ops::try_alloc_reverse_list_in_owner(
        &mut owner,
        commit.exported_roots[0],
        tail,
        39,
    )
    .unwrap()
    .unwrap();
    assert_eq!(words, 16);
    for number in (1..=8).rev() {
        let (head, next) = owner
            .with_owner_term_ref(result, |term| term.cons_words())
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(head, ExecutionWord::small(number).unwrap());
        result = next;
    }
    assert_eq!(result, tail);
}
