//! Synchronous exact equality against the prepared semantic reference.
//!
//! Independent operands are installed under one owner and compared through
//! the selected borrowed kernel and the existing canonical reference engine.

use super::*;

#[derive(Clone, Debug)]
pub(super) enum Shape {
    Small(i64),
    Float(u64),
    Big(bool, Vec<u64>),
    Atom(u8),
    Nil,
    Bin(Vec<u8>),
    Bits(Vec<u8>, u64),
    Tuple(Vec<Shape>),
    List(Vec<Shape>),
    Map(Vec<(Shape, Shape)>),
    /// `{X, X}` nested `depth` times over one shared leaf.
    Shared(usize, Box<Shape>),
}

pub(super) fn float(value: f64) -> Shape {
    Shape::Float(value.to_bits())
}

pub(super) fn stage<'build>(
    builder: &mut TermBuilder<'build>,
    shape: &Shape,
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    match shape {
        Shape::Small(value) => builder.small(*value),
        Shape::Float(bits) => builder.float(f64::from_bits(*bits)),
        Shape::Big(negative, limbs) => builder.integer_from_magnitude(*negative, limbs),
        Shape::Atom(index) => builder.atom(Atom::known(&format!("inline_atom_{index}"))),
        Shape::Nil => builder.nil(),
        Shape::Bin(bytes) => builder.binary(OwnedBinaryBytes::from_vec(bytes.clone())),
        Shape::Bits(bytes, bit_len) => {
            builder.bitstring(OwnedBitstringBytes::try_from_vec(bytes.clone(), *bit_len).unwrap())
        }
        Shape::Tuple(items) => {
            let items = items
                .iter()
                .map(|item| stage(builder, item))
                .collect::<Result<Vec<_>, _>>()?;
            builder.tuple(&items)
        }
        Shape::List(items) => {
            let mut tail = builder.nil()?;
            for item in items.iter().rev() {
                let head = stage(builder, item)?;
                tail = builder.cons(head, tail)?;
            }
            Ok(tail)
        }
        Shape::Map(pairs) => {
            let pairs = pairs
                .iter()
                .map(|(key, value)| Ok((stage(builder, key)?, stage(builder, value)?)))
                .collect::<Result<Vec<_>, RegionSetTermBuildRejection>>()?;
            builder.canonical_map(
                &pairs,
                CanonicalMapBuildBudget::new(
                    pairs.len().max(1),
                    pairs.len() * pairs.len() + 8,
                    100_000_000,
                    MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES,
                ),
            )
        }
        Shape::Shared(depth, leaf) => {
            let mut node = stage(builder, leaf)?;
            for _ in 0..*depth {
                node = builder.tuple(&[node, node])?;
            }
            Ok(node)
        }
    }
}

/// Answers of one pair: `(inline, engine)`.
fn decide(left: &Shape, right: &Shape) -> (Option<bool>, bool) {
    let (exact, reference) = decide_fallible(left, right);
    (Some(exact.unwrap()), reference)
}

fn decide_fallible(
    left: &Shape,
    right: &Shape,
) -> (Result<bool, RegionSetTermProjectionRejection>, bool) {
    decide_relation_fallible(left, right, SemanticEquality::Exact)
}

fn decide_relation_fallible(
    left: &Shape,
    right: &Shape,
    relation: SemanticEquality,
) -> (Result<bool, RegionSetTermProjectionRejection>, bool) {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build(&domain.lease, FreshB5Input::empty()).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let left = stage(builder, left)?;
        let right = stage(builder, right)?;
        let pair = builder.tuple(&[left, right])?;
        builder.select_result(pair)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let commit = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap();
    let answers = owner
        .with_owner_term_ref(commit.exported_root, |pair| {
            pair.with_tuple_element(0, |left| {
                pair.with_tuple_element(1, |right| {
                    let compare = |left: &RegionSetTermRef<'_>, right: &RegionSetTermRef<'_>| {
                        match relation {
                            SemanticEquality::Exact => left.exact_equal(right),
                            SemanticEquality::Equivalent => left.equivalent_equal(right),
                        }
                    };
                    let inline = compare(&left, &right);
                    let engine = left
                        .semantic_equal_with_limit(
                            &right,
                            relation,
                            MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES,
                        )
                        .unwrap();
                    assert_eq!(
                        inline,
                        compare(&right, &left),
                        "synchronous equality is symmetric"
                    );
                    (inline, engine)
                })
                .unwrap()
                .unwrap()
            })
            .unwrap()
            .unwrap()
        })
        .unwrap();
    owner.close();
    answers
}

fn assert_inline(left: &Shape, right: &Shape, expected: bool) {
    let (inline, engine) = decide(left, right);
    assert_eq!(engine, expected, "engine on {left:?} vs {right:?}");
    assert_eq!(inline, Some(expected), "inline on {left:?} vs {right:?}");
}

#[test]
fn synchronous_exact_invokes_activated_sources_for_scalar_fragment_and_store_compositions() {
    let small_map = Shape::Map(vec![(Shape::Small(1), Shape::Small(2))]);
    let small_literal = EtfTerm::Map(vec![(EtfTerm::Integer(1), EtfTerm::Integer(2))]);
    let large_map = |last| {
        Shape::Map(
            (0..40)
                .map(|index| {
                    (
                        Shape::Tuple(vec![Shape::Small(index)]),
                        Shape::Tuple(vec![Shape::Small(if index == 39 { last } else { index })]),
                    )
                })
                .collect(),
        )
    };
    let large_literal = |last| {
        EtfTerm::Map(
            (0..40)
                .map(|index| {
                    (
                        EtfTerm::Tuple(vec![EtfTerm::Integer(index)]),
                        EtfTerm::Tuple(vec![EtfTerm::Integer(if index == 39 {
                            last
                        } else {
                            index
                        })]),
                    )
                })
                .collect(),
        )
    };
    let cases = [
        (Shape::Small(7), EtfTerm::Integer(7), EtfTerm::Integer(8)),
        (
            small_map.clone(),
            small_literal.clone(),
            EtfTerm::Map(vec![(EtfTerm::Integer(1), EtfTerm::Integer(3))]),
        ),
        (large_map(39), large_literal(39), large_literal(-1)),
        (
            Shape::Tuple(vec![
                small_map,
                large_map(39),
                Shape::List(vec![Shape::Small(5); 5_000]),
            ]),
            EtfTerm::Tuple(vec![
                small_literal.clone(),
                large_literal(39),
                EtfTerm::List {
                    elements: vec![EtfTerm::Integer(5); 5_000],
                    tail: Box::new(EtfTerm::Nil),
                },
            ]),
            EtfTerm::Tuple(vec![
                small_literal,
                large_literal(-1),
                EtfTerm::List {
                    elements: vec![EtfTerm::Integer(5); 5_000],
                    tail: Box::new(EtfTerm::Nil),
                },
            ]),
        ),
    ];
    for (case, (resident_shape, literal, unequal)) in cases.into_iter().enumerate() {
        let domain = Domain::new();
        let activate = |value: &EtfTerm, generation| {
            domain
                .lease
                .activate_module_literal_image(
                    &[ModuleLiteralInput::etf(value)],
                    crate::ModuleLiteralActivationIdentity::new(
                        NonZeroU64::new(1).unwrap(),
                        NonZeroU64::new(generation).unwrap(),
                    ),
                    |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
                )
                .unwrap_or_else(|failure| {
                    panic!("activate case {case}, generation {generation}: {failure:?}")
                })
        };
        let first = activate(&literal, 1);
        let independent = activate(&literal, 2);
        let different = activate(&unequal, 3);
        let first = first.select_role(&first.roles()[0]).unwrap();
        let independent = independent.select_role(&independent.roles()[0]).unwrap();
        let different = different.select_role(&different.roles()[0]).unwrap();
        let mut owner = RegionSetOwner::build(&domain.lease, FreshB5Input::empty()).unwrap();
        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let value = stage(builder, &resident_shape)?;
            builder.select_result(value)
        })
        .unwrap()
        .prepare_same_vm_process_term_build(
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
            TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
        )
        .unwrap();
        let root = owner
            .install_prepared_term_build(
                &domain.lease,
                Box::new([]),
                RegionSetFragmentInstallVHeapBase::default(),
                plan,
            )
            .unwrap()
            .exported_root;
        first
            .with_term_ref(|left| {
                match &resident_shape {
                    Shape::Map(pairs) if pairs.len() == 40 => {
                        let SemanticValue::Object(object) = left.root_value().unwrap() else {
                            panic!("large activated map must have a semantic object");
                        };
                        assert_eq!(
                            left.borrowed_exact_map_store(object)
                                .unwrap()
                                .unwrap()
                                .0
                                .len(),
                            40
                        );
                    }
                    Shape::Tuple(_) => {
                        left.with_tuple_element(0, |flat| {
                            let SemanticValue::Object(object) = flat.root_value().unwrap() else {
                                panic!("nested flat map must have a semantic object");
                            };
                            assert!(flat.borrowed_exact_map_store(object).unwrap().is_none());
                        })
                        .unwrap()
                        .unwrap();
                        left.with_tuple_element(1, |hamt| {
                            let SemanticValue::Object(object) = hamt.root_value().unwrap() else {
                                panic!("nested HAMT map must have a semantic object");
                            };
                            assert_eq!(
                                hamt.borrowed_exact_map_store(object)
                                    .unwrap()
                                    .unwrap()
                                    .0
                                    .len(),
                                40
                            );
                        })
                        .unwrap()
                        .unwrap();
                    }
                    _ => {}
                }
                independent
                    .with_term_ref(|right| {
                        assert!(
                            left.exact_equal(&right).unwrap(),
                            "independent activated sources: {resident_shape:?}"
                        );
                        assert!(right.exact_equal(&left).unwrap());
                    })
                    .unwrap();
                different
                    .with_term_ref(|right| {
                        assert!(!left.exact_equal(&right).unwrap());
                        assert!(!right.exact_equal(&left).unwrap());
                    })
                    .unwrap();
                owner
                    .with_owner_term_ref(root, |resident| {
                        assert!(
                            resident.exact_equal_activated(&left).unwrap(),
                            "resident/activated: {resident_shape:?}"
                        );
                        different
                            .with_term_ref(|different| {
                                assert!(!resident.exact_equal_activated(&different).unwrap())
                            })
                            .unwrap();
                    })
                    .unwrap();
            })
            .unwrap();
        owner.close();
    }
}

#[test]
fn synchronous_equivalent_invokes_activated_scalar_fragment_and_store_compositions() {
    let float_term =
        |value: i32| EtfTerm::Float(erly_etf::EtfFloat::try_from(value as f64).unwrap());
    let map_shape = Shape::Map(
        (0..40)
            .map(|index| {
                (
                    Shape::Map(vec![(Shape::Small(index), Shape::Small(index + 1))]),
                    Shape::Tuple(vec![Shape::Small(index)]),
                )
            })
            .collect(),
    );
    let map_literal = |loose, last| {
        EtfTerm::Map(
            (0..40)
                .map(|index| {
                    (
                        EtfTerm::Map(vec![(EtfTerm::Integer(index), EtfTerm::Integer(index + 1))]),
                        EtfTerm::Tuple(vec![if loose {
                            float_term(if index == 39 { last } else { index })
                        } else {
                            EtfTerm::Integer(if index == 39 { last } else { index })
                        }]),
                    )
                })
                .collect(),
        )
    };
    let flat_shape = Shape::Map(vec![(Shape::Small(1), Shape::Small(2))]);
    let flat = |loose| {
        EtfTerm::Map(vec![(
            EtfTerm::Integer(1),
            if loose {
                float_term(2)
            } else {
                EtfTerm::Integer(2)
            },
        )])
    };
    let cases = [
        (
            Shape::Small(7),
            EtfTerm::Integer(7),
            float_term(7),
            float_term(8),
        ),
        (
            flat_shape.clone(),
            flat(false),
            flat(true),
            EtfTerm::Map(vec![(EtfTerm::Integer(1), float_term(3))]),
        ),
        (
            map_shape.clone(),
            map_literal(false, 39),
            map_literal(true, 39),
            map_literal(true, -1),
        ),
        (
            Shape::Tuple(vec![flat_shape, map_shape]),
            EtfTerm::Tuple(vec![flat(false), map_literal(false, 39)]),
            EtfTerm::Tuple(vec![flat(true), map_literal(true, 39)]),
            EtfTerm::Tuple(vec![flat(true), map_literal(true, -1)]),
        ),
    ];
    for (case, (shape, literal, equivalent, unequal)) in cases.into_iter().enumerate() {
        let domain = Domain::new();
        let activate = |value: &EtfTerm, generation| {
            domain
                .lease
                .activate_module_literal_image(
                    &[ModuleLiteralInput::etf(value)],
                    crate::ModuleLiteralActivationIdentity::new(
                        NonZeroU64::new(1).unwrap(),
                        NonZeroU64::new(generation).unwrap(),
                    ),
                    |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
                )
                .unwrap_or_else(|error| panic!("activate equivalent case {case}: {error:?}"))
        };
        let first = activate(&literal, 1);
        let second = activate(&equivalent, 2);
        let different = activate(&unequal, 3);
        let first = first.select_role(&first.roles()[0]).unwrap();
        let second = second.select_role(&second.roles()[0]).unwrap();
        let different = different.select_role(&different.roles()[0]).unwrap();
        let mut owner = RegionSetOwner::build(&domain.lease, FreshB5Input::empty()).unwrap();
        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let value = stage(builder, &shape)?;
            builder.select_result(value)
        })
        .unwrap()
        .prepare_same_vm_process_term_build(
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
            TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
        )
        .unwrap();
        let root = owner
            .install_prepared_term_build(
                &domain.lease,
                Box::new([]),
                RegionSetFragmentInstallVHeapBase::default(),
                plan,
            )
            .unwrap()
            .exported_root;
        first
            .with_term_ref(|left| {
                if case == 2 {
                    let SemanticValue::Object(object) = left.root_value().unwrap() else {
                        panic!("map source");
                    };
                    assert_eq!(
                        left.borrowed_exact_map_store(object)
                            .unwrap()
                            .unwrap()
                            .0
                            .len(),
                        40
                    );
                }
                second
                    .with_term_ref(|right| {
                        assert!(left.equivalent_equal(&right).unwrap());
                        assert!(right.equivalent_equal(&left).unwrap());
                        assert!(!left.exact_equal(&right).unwrap());
                        owner
                            .with_owner_term_ref(root, |resident| {
                                assert!(resident.equivalent_equal_activated(&right).unwrap());
                                assert!(!resident.exact_equal_activated(&right).unwrap());
                            })
                            .unwrap();
                    })
                    .unwrap();
                different
                    .with_term_ref(|right| {
                        assert!(!left.equivalent_equal(&right).unwrap());
                        assert!(!right.equivalent_equal(&left).unwrap());
                        owner
                            .with_owner_term_ref(root, |resident| {
                                assert!(!resident.equivalent_equal_activated(&right).unwrap());
                            })
                            .unwrap();
                    })
                    .unwrap();
            })
            .unwrap();
        owner.close();
    }
}

#[test]
fn exact_stack_refusal_preserves_the_readable_owner() {
    use Shape::*;
    let value = Tuple(vec![Tuple(vec![Small(1)]), Small(2)]);
    {
        let _fault = super::super::exact_equality::refuse_stack_reservations();
        let (exact, reference) = decide_fallible(&value, &value);
        assert_eq!(exact, Err(RegionSetTermProjectionRejection::Allocation));
        assert!(
            reference,
            "the original operands remain readable after refusal"
        );
    }
    assert_inline(&value, &value, true);
}

fn assert_equivalent(left: &Shape, right: &Shape, expected: bool) {
    let (selected, reference) = decide_relation_fallible(left, right, SemanticEquality::Equivalent);
    assert_eq!(
        selected.unwrap(),
        expected,
        "selected {left:?} == {right:?}"
    );
    assert_eq!(reference, expected, "reference {left:?} == {right:?}");
}

#[test]
fn synchronous_equivalent_preserves_numeric_precision_and_signed_zero() {
    use Shape::*;
    for (left, right, expected) in [
        (Small(1), float(1.0), true),
        (Small(0), float(-0.0), true),
        (float(0.0), float(-0.0), true),
        (
            Small(9_007_199_254_740_992),
            float(9_007_199_254_740_992.0),
            true,
        ),
        (
            Small(9_007_199_254_740_993),
            float(9_007_199_254_740_992.0),
            false,
        ),
        (
            Big(false, vec![0, 1]),
            float(18_446_744_073_709_551_616.0),
            true,
        ),
        (
            Big(false, vec![1, 1]),
            float(18_446_744_073_709_551_616.0),
            false,
        ),
        (
            Big(true, vec![0, 1]),
            float(-18_446_744_073_709_551_616.0),
            true,
        ),
    ] {
        assert_equivalent(&left, &right, expected);
    }
    assert_equivalent(
        &List(vec![Small(5); 8_192]),
        &List(vec![float(5.0); 8_192]),
        true,
    );
    assert_equivalent(
        &Tuple(vec![Small(5); 8_192]),
        &Tuple(vec![float(5.0); 8_192]),
        true,
    );
    let (mut left, mut right) = (Small(7), float(7.0));
    for _ in 0..512 {
        left = Tuple(vec![left, Small(3)]);
        right = Tuple(vec![right, float(3.0)]);
    }
    assert_equivalent(&left, &right, true);
}

#[test]
fn synchronous_equivalent_inherits_mode_through_fun_env_improper_lists_and_records() {
    let domain = Domain::new();
    let creator = domain.vm.mint_pid(0, 0).unwrap();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let integer = builder.small(7)?;
        let float = builder.float(7.0)?;
        let first_fun = builder.local_fun(
            Atom::known("equivalent_fun"),
            creator.clone(),
            0,
            7,
            5,
            91,
            [0x5a; 16],
            &[integer],
        )?;
        let second_fun = builder.local_fun(
            Atom::known("equivalent_fun"),
            creator.clone(),
            0,
            7,
            5,
            91,
            [0x5a; 16],
            &[float],
        )?;
        let integer_tail = builder.small(3)?;
        let float_tail = builder.float(3.0)?;
        let first_list = builder.cons(integer, integer_tail)?;
        let second_list = builder.cons(float, float_tail)?;
        let module = builder.atom(Atom::known("equivalent_record_module"))?;
        let name = builder.atom(Atom::known("equivalent_record"))?;
        let field = builder.atom(Atom::known("value"))?;
        let first_record = builder.native_record(module, name, true, &[(field, integer)])?;
        let second_record = builder.native_record(module, name, true, &[(field, float)])?;
        let result = builder.tuple(&[
            first_fun,
            second_fun,
            first_list,
            second_list,
            first_record,
            second_record,
        ])?;
        builder.select_result(result)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let root = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap()
        .exported_root;
    owner
        .with_owner_term_ref(root, |tuple| {
            for (left_index, right_index) in [(0, 1), (2, 3), (4, 5)] {
                tuple
                    .with_tuple_element(left_index, |left| {
                        tuple
                            .with_tuple_element(right_index, |right| {
                                assert!(left.equivalent_equal(&right).unwrap());
                                assert!(right.equivalent_equal(&left).unwrap());
                                assert!(!left.exact_equal(&right).unwrap());
                            })
                            .unwrap()
                            .unwrap();
                    })
                    .unwrap()
                    .unwrap();
            }
        })
        .unwrap();
    owner.close();
}

#[test]
fn synchronous_equivalent_keeps_whole_map_keys_exact_and_restores_values() {
    use Shape::*;
    let map = |key, value| Map(vec![(key, value)]);
    let left = map(Small(1), Small(2));
    let right = map(Small(1), float(2.0));
    assert_equivalent(&left, &right, true);
    assert_equivalent(&map(Small(1), Nil), &map(float(1.0), Nil), false);
    assert_equivalent(
        &map(left.clone(), Small(3)),
        &map(right.clone(), float(3.0)),
        false,
    );
    assert_equivalent(
        &Tuple(vec![left.clone(), map(left.clone(), Nil)]),
        &Tuple(vec![right, map(map(Small(1), float(2.0)), Nil)]),
        false,
    );
    for width in [32, 40] {
        let pairs = |loose| {
            (0..width)
                .map(|index| {
                    let key = if index == 1 { float(1.0) } else { Small(index) };
                    let value = if loose {
                        float(index as f64)
                    } else {
                        Small(index)
                    };
                    (key, value)
                })
                .collect()
        };
        assert_equivalent(&Map(pairs(false)), &Map(pairs(true)), true);
    }
}

#[test]
fn synchronous_equivalent_stack_refusal_preserves_the_readable_owner() {
    use Shape::*;
    let left = Tuple(vec![Tuple(vec![Small(1)]), Small(2)]);
    let right = Tuple(vec![Tuple(vec![float(1.0)]), float(2.0)]);
    {
        let _fault = super::super::exact_equality::refuse_stack_reservations();
        let (selected, reference) =
            decide_relation_fallible(&left, &right, SemanticEquality::Equivalent);
        assert_eq!(selected, Err(RegionSetTermProjectionRejection::Allocation));
        assert!(reference, "operands remain readable after refusal");
    }
    assert_equivalent(&left, &right, true);
}

#[test]
fn scalar_families_follow_exact_equality() {
    use Shape::*;
    assert_inline(&Small(1), &Small(1), true);
    assert_inline(&Small(1), &float(1.0), false);
    assert_inline(&float(1.0), &float(1.0), true);
    assert_inline(&float(0.0), &float(-0.0), false);
    assert_inline(&float(-0.0), &float(-0.0), true);
    assert_inline(&Atom(1), &Atom(1), true);
    assert_inline(&Atom(1), &Atom(2), false);
    assert_inline(&Nil, &Nil, true);
    assert_inline(&Nil, &Small(0), false);
    assert_inline(&Nil, &List(vec![Nil]), false);
}

#[test]
fn bignums_compare_by_sign_and_magnitude_never_against_floats() {
    use Shape::*;
    let big = Big(false, vec![0, 1]);
    assert_inline(&big, &Big(false, vec![0, 1]), true);
    assert_inline(&big, &Big(true, vec![0, 1]), false);
    assert_inline(&big, &Big(false, vec![1, 1]), false);
    assert_inline(&big, &float(18_446_744_073_709_551_616.0), false);
    assert_inline(&big, &Small(1 << 40), false);
    assert_inline(
        &Big(false, vec![u64::MAX]),
        &Big(false, vec![u64::MAX]),
        true,
    );
}

#[test]
fn binaries_and_bitstrings_compare_by_every_bit() {
    use Shape::*;
    assert_inline(&Bin(vec![1, 2, 3]), &Bin(vec![1, 2, 3]), true);
    assert_inline(&Bin(vec![1, 2, 3]), &Bin(vec![1, 2, 4]), false);
    assert_inline(&Bin(vec![1, 2, 3]), &Bin(vec![1, 2]), false);
    assert_inline(&Bin(vec![0x80]), &Bits(vec![0x80], 1), false);
    assert_inline(&Bits(vec![0x80], 1), &Bits(vec![0x80], 1), true);
    assert_inline(&Bits(vec![0x80], 1), &Bits(vec![0x00], 1), false);
    let wide = vec![0xa5; 1024];
    let mut near = wide.clone();
    *near.last_mut().unwrap() ^= 1;
    assert_inline(&Bin(wide.clone()), &Bin(wide), true);
    assert_inline(&Bin(near.clone()), &Bin(vec![0xa5; 1024]), false);
}

#[test]
fn compound_terms_distinguish_integer_from_float_at_any_depth() {
    use Shape::*;
    let nest = |leaf: Shape| {
        Tuple(vec![
            Atom(0),
            List(vec![Small(7), Tuple(vec![Nil, leaf]), Small(9)]),
        ])
    };
    assert_inline(&nest(Small(1)), &nest(Small(1)), true);
    assert_inline(&nest(Small(1)), &nest(float(1.0)), false);
    assert_inline(&nest(float(0.0)), &nest(float(-0.0)), false);
    assert_inline(&nest(Bin(vec![1])), &nest(Bin(vec![1])), true);
    assert_inline(
        &Tuple(vec![Small(1)]),
        &Tuple(vec![Small(1), Small(1)]),
        false,
    );
    assert_inline(&Tuple(vec![]), &Nil, false);
}

#[test]
fn flat_maps_compare_keys_exactly_and_values_exactly() {
    use Shape::*;
    let map = |key: Shape, value: Shape| Map(vec![(key, value)]);
    assert_inline(&map(Small(1), Atom(0)), &map(Small(1), Atom(0)), true);
    assert_inline(&map(Small(1), Atom(0)), &map(float(1.0), Atom(0)), false);
    assert_inline(&map(Small(1), Small(2)), &map(Small(1), float(2.0)), false);
    assert_inline(
        &map(Tuple(vec![Small(1), Bin(vec![9])]), Nil),
        &map(Tuple(vec![Small(1), Bin(vec![9])]), Nil),
        true,
    );
    assert_inline(
        &map(Tuple(vec![Small(1), Bin(vec![9])]), Nil),
        &map(Tuple(vec![Small(1), Bin(vec![8])]), Nil),
        false,
    );
    assert_inline(&map(float(0.0), Nil), &map(float(-0.0), Nil), false);
}

#[test]
fn long_and_wide_values_complete_without_a_work_bound() {
    use Shape::*;
    let list = |count: i64| List((0..count).map(Small).collect());
    assert_inline(&list(100), &list(100), true);
    assert_inline(&list(1_000), &list(1_000), true);
    assert_inline(&list(5_000), &list(5_000), true);

    let mut late = (0..5_000).map(Small).collect::<Vec<_>>();
    *late.last_mut().unwrap() = Small(-1);
    assert_inline(&list(5_000), &List(late), false);
    let mut early = (0..5_000).map(Small).collect::<Vec<_>>();
    early[1] = Small(-1);
    assert_inline(&list(5_000), &List(early), false);

    let wide = |count: i64| Tuple((0..count).map(Small).collect());
    assert_inline(&wide(600), &wide(600), true);
    assert_inline(&wide(5_000), &wide(5_000), true);
}

#[test]
fn shared_substructure_retains_exact_results() {
    use Shape::*;
    assert_inline(
        &Shared(8, Box::new(Small(1))),
        &Shared(8, Box::new(Small(1))),
        true,
    );
    assert_inline(
        &Shared(12, Box::new(Small(1))),
        &Shared(12, Box::new(Small(1))),
        true,
    );
    assert_inline(
        &Shared(8, Box::new(Small(1))),
        &Shared(8, Box::new(float(1.0))),
        false,
    );
}

#[test]
fn deep_pending_objects_use_fallible_remainder_frames() {
    use Shape::*;
    let comb = |depth: usize| {
        let mut term = Nil;
        for _ in 0..depth {
            term = Tuple(vec![Tuple(vec![Small(1)]), term]);
        }
        term
    };
    assert_inline(&comb(20), &comb(20), true);
    let (inline, engine) = decide(&comb(300), &comb(300));
    assert!(engine);
    assert_eq!(inline, Some(true));
}

pub(super) mod properties {
    use super::*;
    use proptest::collection::vec;

    pub(crate) fn leaf() -> impl Strategy<Value = Shape> {
        prop_oneof![
            (-3_i64..4).prop_map(Shape::Small),
            prop_oneof![
                Just(0.0_f64),
                Just(-0.0),
                Just(1.0),
                Just(-1.0),
                Just(2.0),
                Just(1.5)
            ]
            .prop_map(float),
            (any::<bool>(), vec(1_u64..4, 1..3)).prop_map(|(negative, mut limbs)| {
                limbs.push(1);
                Shape::Big(negative, limbs)
            }),
            (0_u8..3).prop_map(Shape::Atom),
            Just(Shape::Nil),
            vec(0_u8..3, 0..70).prop_map(Shape::Bin),
            (vec(0_u8..3, 1..4), 1_u64..8).prop_map(|(bytes, bits)| {
                let mut bytes = bytes;
                bytes.truncate(1);
                let mask = !0_u8 << (8 - bits);
                bytes[0] &= mask;
                Shape::Bits(bytes, bits)
            }),
        ]
    }

    pub(crate) fn shape() -> impl Strategy<Value = Shape> {
        leaf().prop_recursive(4, 40, 4, |inner| {
            prop_oneof![
                vec(inner.clone(), 0..4).prop_map(Shape::Tuple),
                vec(inner.clone(), 0..4).prop_map(Shape::List),
                vec((inner.clone(), inner), 0..3).prop_map(|pairs| {
                    // Distinct by construction: the builder refuses a
                    // collapsed duplicate, and `twin` still reaches the key.
                    Shape::Map(
                        pairs
                            .into_iter()
                            .enumerate()
                            .map(|(index, (key, value))| {
                                (Shape::Tuple(vec![Shape::Small(index as i64), key]), value)
                            })
                            .collect(),
                    )
                }),
            ]
        })
    }

    /// Replace the `which`-th leaf by its near twin: the value that differs
    /// from it only in the way exact equality must notice.
    pub(crate) fn twin(shape: &Shape, which: &mut usize) -> Shape {
        let visit = |leaf: &Shape, which: &mut usize| -> Shape {
            if *which > 0 {
                *which -= 1;
                return leaf.clone();
            }
            *which = usize::MAX;
            match leaf {
                Shape::Small(value) => float(*value as f64),
                Shape::Float(bits) => match f64::from_bits(*bits) {
                    value if value.fract() == 0.0 && value != 0.0 => Shape::Small(value as i64),
                    _ => Shape::Float(bits ^ (1 << 63)),
                },
                Shape::Big(negative, limbs) => Shape::Big(!negative, limbs.clone()),
                Shape::Atom(index) => Shape::Atom(index + 1),
                Shape::Nil => Shape::Small(0),
                Shape::Bin(bytes) => {
                    let mut bytes = bytes.clone();
                    match bytes.last_mut() {
                        Some(last) => *last ^= 1,
                        None => bytes.push(0),
                    }
                    Shape::Bin(bytes)
                }
                Shape::Bits(bytes, bits) => {
                    let mut bytes = bytes.clone();
                    bytes[0] ^= 0x80;
                    Shape::Bits(bytes, *bits)
                }
                other => other.clone(),
            }
        };
        match shape {
            Shape::Tuple(items) => {
                Shape::Tuple(items.iter().map(|item| twin(item, which)).collect())
            }
            Shape::List(items) => Shape::List(items.iter().map(|item| twin(item, which)).collect()),
            Shape::Map(pairs) => Shape::Map(
                pairs
                    .iter()
                    .map(|(key, value)| (twin(key, which), twin(value, which)))
                    .collect(),
            ),
            Shape::Shared(depth, leaf) => Shape::Shared(*depth, Box::new(twin(leaf, which))),
            leaf => visit(leaf, which),
        }
    }

    pub(crate) fn has_map_or_big(shape: &Shape) -> bool {
        match shape {
            Shape::Map(_) | Shape::Big(..) => true,
            Shape::Tuple(items) | Shape::List(items) => items.iter().any(has_map_or_big),
            Shape::Shared(_, leaf) => has_map_or_big(leaf),
            _ => false,
        }
    }

    pub(crate) fn structurally_equal(left: &Shape, right: &Shape) -> bool {
        match (left, right) {
            (Shape::Small(a), Shape::Small(b)) => a == b,
            (Shape::Float(a), Shape::Float(b)) => a == b,
            (Shape::Atom(a), Shape::Atom(b)) => a == b,
            (Shape::Big(an, a), Shape::Big(bn, b)) => an == bn && a == b,
            (Shape::Nil, Shape::Nil) => true,
            (Shape::List(items), Shape::Nil) | (Shape::Nil, Shape::List(items)) => items.is_empty(),
            (Shape::Bin(a), Shape::Bin(b)) => a == b,
            (Shape::Bits(a, x), Shape::Bits(b, y)) => a == b && x == y,
            (Shape::Tuple(a), Shape::Tuple(b)) | (Shape::List(a), Shape::List(b)) => {
                a.len() == b.len() && a.iter().zip(b).all(|(a, b)| structurally_equal(a, b))
            }
            _ => false,
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(400))]

        #[test]
        fn inline_never_disagrees_with_the_engine_on_near_equal_pairs(
            left in shape(),
            which in 0_usize..12,
        ) {
            let right = twin(&left, &mut which.clone());
            let (inline, engine) = decide(&left, &right);
            // The independent reference retains its canonical preparation.
            prop_assert_eq!(inline, Some(engine), "{:?} vs {:?}", left, right);
            if !has_map_or_big(&left) && !has_map_or_big(&right) {
                prop_assert_eq!(engine, structurally_equal(&left, &right));
            }
        }

        #[test]
        fn inline_agrees_on_independent_pairs_and_on_identity(
            left in shape(),
            right in shape(),
        ) {
            let (inline, engine) = decide(&left, &right);
            prop_assert_eq!(inline, Some(engine), "{:?} vs {:?}", left, right);
            let (inline, engine) = decide(&left, &left);
            prop_assert_eq!((inline, engine), (Some(true), true));
        }
    }
}

#[test]
fn wide_flat_equality_prepares_each_atom_permutation_once() {
    let domain = Domain::new();
    let keys = (0..96)
        .rev()
        .map(|index| Atom::known(&format!("wide_flat_control_{index:03}")))
        .map(|key| atom_registry::intern_atom(&key))
        .collect::<Vec<_>>();
    let children = keys
        .iter()
        .enumerate()
        .flat_map(|(index, key)| {
            [
                ExecutionWord::atom(key.index()).unwrap(),
                ExecutionWord::small(index as i64).unwrap(),
            ]
        })
        .collect::<Vec<_>>();
    let descriptor = || {
        ResidentDescriptorInput::FlatMap(
            ResidentFlatMapDescriptor::new(
                keys.len(),
                FlatMapPhysicalOrder::CanonicalAtBuild,
                children.clone().into_boxed_slice(),
            )
            .unwrap(),
        )
    };
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![Some(descriptor()), Some(descriptor())].into_boxed_slice(),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 2,
        },
    )
    .unwrap();
    owner
        .with_owner_term_ref(external_word(1), |left| {
            owner
                .with_owner_term_ref(external_word(2), |right| {
                    let before = super::super::exact_equality::wide_flat_preparations();
                    assert!(left.equivalent_equal(&right).unwrap());
                    assert_eq!(
                        super::super::exact_equality::wide_flat_preparations() - before,
                        2
                    );
                    assert!(left.exact_equal(&right).unwrap());
                })
                .unwrap();
        })
        .unwrap();
    owner.close();
}

#[test]
fn large_canonical_map_equality_uses_hamt_routes() {
    let domain = Domain::new();
    let keys = (0..96)
        .map(|index| Atom::known(&format!("wide_equal_key_{index:03}")))
        .collect::<Vec<_>>();
    // Canonical-at-build atom indices deliberately disagree with names.
    for key in keys.iter().rev() {
        atom_registry::intern_atom(key);
    }
    let literal = |loose| {
        EtfTerm::Map(
            keys.iter()
                .enumerate()
                .map(|(index, key)| {
                    (
                        EtfTerm::Atom(key.clone()),
                        if loose {
                            EtfTerm::Float(erly_etf::EtfFloat::try_from(index as f64).unwrap())
                        } else {
                            EtfTerm::Integer(index as i32)
                        },
                    )
                })
                .collect(),
        )
    };
    let stores = domain
        .lease
        .activate_module_literal_image(
            &[
                ModuleLiteralInput::etf(&literal(false)),
                ModuleLiteralInput::etf(&literal(true)),
            ],
            crate::ModuleLiteralActivationIdentity::new(
                NonZeroU64::new(1).unwrap(),
                NonZeroU64::new(1).unwrap(),
            ),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let mut maps = Vec::new();
        for (loose, changed) in [(false, false), (true, false), (false, true)] {
            let fields = keys
                .iter()
                .enumerate()
                .map(|(index, key)| {
                    let value = if changed && index == 95 {
                        -1
                    } else {
                        index as i64
                    };
                    let value = if loose {
                        builder.float(value as f64)?
                    } else {
                        builder.small(value)?
                    };
                    Ok((key.clone(), value))
                })
                .collect::<Result<Vec<_>, RegionSetTermBuildRejection>>()?;
            maps.push(builder.ordered_atom_map(&fields)?);
        }
        let outer_key = builder.atom(Atom::known("wide_equal_outer"))?;
        let value = builder.small(7)?;
        let nested = builder.singleton_map(outer_key, maps[0])?;
        let nested_loose = builder.singleton_map(outer_key, maps[1])?;
        let exact_key = builder.singleton_map(maps[0], value)?;
        let loose_key = builder.singleton_map(maps[1], value)?;
        maps.extend([nested, nested_loose, exact_key, loose_key]);
        let result = builder.tuple(&maps)?;
        builder.select_result(result)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let root = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap()
        .exported_root;
    owner
        .with_owner_term_ref(root, |tuple| {
            for (left_index, right_index, expected) in [
                (0, 1, true),
                (1, 0, true),
                (0, 2, false),
                (3, 4, true),
                (5, 6, false),
            ] {
                tuple
                    .with_tuple_element(left_index, |left| {
                        tuple
                            .with_tuple_element(right_index, |right| {
                                let before = super::super::exact_equality::wide_flat_preparations();
                                assert_eq!(left.equivalent_equal(&right).unwrap(), expected);
                                assert_eq!(
                                    super::super::exact_equality::wide_flat_preparations() - before,
                                    0
                                );
                                assert!(!left.exact_equal(&right).unwrap());
                            })
                            .unwrap()
                            .unwrap();
                    })
                    .unwrap()
                    .unwrap();
            }
            for (ordinal, role) in stores.roles().iter().enumerate() {
                stores
                    .select_role(role)
                    .unwrap()
                    .with_term_ref(|store| {
                        let SemanticValue::Object(object) = store.root_value().unwrap() else {
                            panic!("activated map");
                        };
                        assert!(
                            store.borrowed_exact_map_store(object).unwrap().is_some(),
                            "the mixed operand is an actual routed Store"
                        );
                        for (index, expected) in [(0, true), (2, false)] {
                            tuple
                                .with_tuple_element(index, |map| {
                                    let source = map.semantic_source().unwrap();
                                    let SemanticValue::Object(LiveSemanticObject::Resident(
                                        LiveResidentSemanticObject::Direct { space, start },
                                    )) = source.root_value().unwrap()
                                    else {
                                        panic!("native map is a direct allocation");
                                    };
                                    assert!(matches!(
                                        DirectMapAllocationView::at(&source.source, space, start)
                                            .unwrap().unwrap().kind(),
                                        DirectMapAllocationKind::HamtHead { map_size, .. } if map_size == keys.len()
                                    ));
                                    let before =
                                        super::super::exact_equality::wide_flat_preparations();
                                    assert_eq!(
                                        map.equivalent_equal_activated(&store).unwrap(),
                                        expected
                                    );
                                    assert_eq!(
                                        super::super::exact_equality::wide_flat_preparations()
                                            - before,
                                        0
                                    );
                                    assert_eq!(
                                        map.exact_equal_activated(&store).unwrap(),
                                        expected && ordinal == 0
                                    );
                                })
                                .unwrap()
                                .unwrap();
                        }
                    })
                    .unwrap();
            }
            tuple
                .with_tuple_element(0, |left| {
                    tuple
                        .with_tuple_element(1, |right| {
                            {
                                let _fault =
                                    super::super::exact_equality::refuse_stack_reservations();
                                assert_eq!(
                                    left.equivalent_equal(&right),
                                    Err(RegionSetTermProjectionRejection::Allocation)
                                );
                            }
                            assert!(left.equivalent_equal(&right).unwrap());
                        })
                        .unwrap()
                        .unwrap();
                })
                .unwrap()
                .unwrap();
        })
        .unwrap();
    owner.close();
}
