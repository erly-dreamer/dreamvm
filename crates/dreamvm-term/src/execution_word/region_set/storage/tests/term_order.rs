//! Borrowed term order laws, including mixed physical map schedules.

use super::inline_exact::{Shape, float, stage};
use super::*;
use std::cmp::Ordering as TermOrdering;

fn with_pair_in(
    domain: &Domain,
    build: impl for<'build> FnOnce(
        &mut TermBuilder<'build>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection>,
    check: impl FnOnce(RegionSetTermRef<'_>, RegionSetTermRef<'_>),
) {
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let pair = build(builder)?;
        builder.select_result(pair)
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
        .with_owner_term_ref(root, |pair| {
            pair.with_tuple(|tuple| {
                assert_eq!(tuple.arity(), 2);
                assert!(matches!(
                    tuple.with_element(2, |_| ()),
                    Err(RegionSetTermProjectionRejection::TupleIndexOutOfBounds {
                        index: 2,
                        arity: 2
                    })
                ));
                tuple
                    .with_element(0, |left| {
                        tuple
                            .with_element(1, |right| check(left, right))
                            .unwrap();
                    })
                    .unwrap();
            })
            .unwrap()
            .unwrap();
        })
        .unwrap();
    owner.close();
}

fn with_pair(
    build: impl for<'build> FnOnce(
        &mut TermBuilder<'build>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection>,
    check: impl FnOnce(RegionSetTermRef<'_>, RegionSetTermRef<'_>),
) {
    with_pair_in(&Domain::new(), build, check);
}

fn assert_order(left: &Shape, right: &Shape, total: TermOrdering, arithmetic: TermOrdering) {
    with_pair(
        |builder| {
            let left = stage(builder, left)?;
            let right = stage(builder, right)?;
            builder.tuple(&[left, right])
        },
        |left, right| {
            assert_eq!(left.total_cmp(&right), Ok(total));
            assert_eq!(right.total_cmp(&left), Ok(total.reverse()));
            assert_eq!(left.arithmetic_cmp(&right), Ok(arithmetic));
            assert_eq!(right.arithmetic_cmp(&left), Ok(arithmetic.reverse()));
        },
    );
}

#[test]
fn borrowed_order_keeps_exact_numeric_keys_and_arithmetic_precision() {
    use Shape::*;
    use TermOrdering::*;
    for (left, right, total, arithmetic) in [
        (Small(1), float(1.0), Less, Equal),
        (Small(2), float(1.0), Less, Greater),
        (Small(-2), float(-1.0), Less, Less),
        (
            Small(9_007_199_254_740_993),
            float(9_007_199_254_740_992.0),
            Less,
            Greater,
        ),
        (
            Small(-9_007_199_254_740_993),
            float(-9_007_199_254_740_992.0),
            Less,
            Less,
        ),
        (float(-0.0), float(0.0), Less, Equal),
        (Small(0), float(-f64::from_bits(1)), Less, Greater),
        (Small(0), float(f64::from_bits(1)), Less, Less),
        (
            Big(false, vec![0, 1]),
            float(18_446_744_073_709_551_616.0),
            Less,
            Equal,
        ),
        (
            Big(false, vec![1, 1]),
            float(18_446_744_073_709_551_616.0),
            Less,
            Greater,
        ),
        (
            Big(true, vec![1, 1]),
            float(-18_446_744_073_709_551_616.0),
            Less,
            Less,
        ),
        (
            Tuple(vec![Small(2)]),
            Tuple(vec![float(1.0)]),
            Less,
            Greater,
        ),
        (
            List(vec![Small(1), Small(3)]),
            List(vec![float(1.0), Small(2)]),
            Less,
            Greater,
        ),
    ] {
        assert_order(&left, &right, total, arithmetic);
    }
    let mut huge = vec![0; 17];
    huge[16] = 1;
    assert_order(&Big(false, huge), &float(f64::MAX), Less, Greater);
}

#[test]
fn borrowed_order_compares_all_map_keys_before_any_values() {
    use Shape::*;
    use TermOrdering::*;
    for width in [2, 31, 32, 33, 40] {
        let pairs = |last_key, first_value| {
            (0..width)
                .map(|index| {
                    (
                        Small(if index == width - 1 { last_key } else { index }),
                        Small(if index == 0 { first_value } else { index }),
                    )
                })
                .collect()
        };
        // A value at the least key disagrees in the opposite direction.
        assert_order(
            &Map(pairs(width, 99)),
            &Map(pairs(width + 1, -99)),
            Less,
            Less,
        );
        assert_order(&Map(pairs(width, -99)), &Map(pairs(width, 99)), Less, Less);
        let mut reversed = pairs(width, 99);
        reversed.reverse();
        assert_order(&Map(pairs(width, 99)), &Map(reversed), Equal, Equal);
    }
    let map = |key, value| Map(vec![(key, value)]);
    assert_order(
        &map(Small(1), Small(9)),
        &map(float(1.0), Small(-9)),
        Less,
        Less,
    );
    assert_order(
        &map(Small(1), Small(2)),
        &map(Small(1), float(2.0)),
        Less,
        Equal,
    );
    // Arithmetic mode cannot leak into any part of a compound map key.
    assert_order(
        &map(Tuple(vec![Small(1)]), Small(9)),
        &map(Tuple(vec![float(1.0)]), Small(-9)),
        Less,
        Less,
    );
    assert_order(
        &map(map(Small(1), Small(2)), Small(9)),
        &map(map(Small(1), float(2.0)), Small(-9)),
        Less,
        Less,
    );
    // Compound map keys retain the same iterative stack.
    let nested = |offset| {
        Map((0..40)
            .rev()
            .map(|i| {
                (
                    Map(vec![(Small(i), Small(i))]),
                    Small(if i == 0 { offset } else { i }),
                )
            })
            .collect())
    };
    assert_order(&nested(1), &nested(2), Less, Less);
}

#[test]
fn borrowed_order_retains_rank_binary_prefix_and_tuple_arity_laws() {
    use Shape::*;
    use TermOrdering::*;
    let ranked = [
        Small(0),
        float(0.0),
        Atom(1),
        Tuple(vec![]),
        Map(vec![]),
        Nil,
        List(vec![Small(0)]),
        Bin(vec![]),
    ];
    for pair in ranked.windows(2) {
        let arithmetic = if matches!(pair[0], Small(_)) {
            Equal
        } else {
            Less
        };
        assert_order(&pair[0], &pair[1], Less, arithmetic);
    }
    assert_order(
        &Tuple(vec![Small(99)]),
        &Tuple(vec![Small(-1), Small(-1)]),
        Less,
        Less,
    );
    assert_order(&Bin(vec![0x80]), &Bits(vec![0x80, 0], 9), Less, Less);
    assert_order(&Bits(vec![0x80], 1), &Bin(vec![0x81]), Less, Less);
    assert_order(&Bits(vec![0x80], 1), &Bits(vec![0x40], 2), Greater, Greater);
}

#[test]
fn borrowed_order_reuses_record_definition_order_and_fun_environment_mode() {
    use TermOrdering::*;
    let domain = Domain::new();
    let creator = domain.vm.mint_pid(0, 0).unwrap();
    with_pair(
        |builder| {
            let module = builder.atom(Atom::known("order_record_module"))?;
            let name = builder.atom(Atom::known("order_record"))?;
            let a = builder.atom(Atom::known("a"))?;
            let z = builder.atom(Atom::known("z"))?;
            let one = builder.small(1)?;
            let two = builder.small(2)?;
            let left = builder.native_record(module, name, true, &[(z, one), (a, two)])?;
            let right = builder.native_record(module, name, true, &[(a, two), (z, one)])?;
            builder.tuple(&[left, right])
        },
        |left, right| {
            assert_eq!(left.total_cmp(&right), Ok(Greater));
            assert_eq!(left.arithmetic_cmp(&right), Ok(Greater));
        },
    );
    // RECORD_EXT permits duplicate field names. Their admitted definition
    // grouping still controls order, rather than a fresh lexical regrouping.
    with_pair(
        |builder| {
            let module = builder.atom(Atom::known("order_record_module"))?;
            let name = builder.atom(Atom::known("order_record"))?;
            let a = builder.atom(Atom::known("a"))?;
            let z = builder.atom(Atom::known("z"))?;
            let one = builder.small(1)?;
            let two = builder.small(2)?;
            let high = builder.small(99)?;
            let low = builder.small(-99)?;
            let left = builder.native_record(
                module,
                name,
                false,
                &[(z, one), (a, high), (z, one), (a, high)],
            )?;
            let right = builder.native_record(
                module,
                name,
                false,
                &[(z, two), (a, low), (z, two), (a, low)],
            )?;
            builder.tuple(&[left, right])
        },
        |left, right| {
            assert_eq!(left.total_cmp(&right), Ok(Less));
            assert_eq!(left.arithmetic_cmp(&right), Ok(Less));
        },
    );
    with_pair_in(
        &domain,
        |builder| {
            let integer = builder.small(7)?;
            let float = builder.float(7.0)?;
            let left = builder.local_fun(
                Atom::known("order_fun"),
                creator.clone(),
                0,
                7,
                5,
                91,
                [0x5a; 16],
                &[integer],
            )?;
            let right = builder.local_fun(
                Atom::known("order_fun"),
                creator.clone(),
                0,
                7,
                5,
                91,
                [0x5a; 16],
                &[float],
            )?;
            let first_tail = builder.cons(integer, integer)?;
            let second_tail = builder.cons(float, float)?;
            let left = builder.tuple(&[left, first_tail])?;
            let right = builder.tuple(&[right, second_tail])?;
            builder.tuple(&[left, right])
        },
        |left, right| {
            assert_eq!(left.total_cmp(&right), Ok(Less));
            assert_eq!(left.arithmetic_cmp(&right), Ok(Equal));
        },
    );
}

#[test]
fn borrowed_order_deep_remainders_spill_without_a_work_or_depth_cap() {
    with_pair(
        |builder| {
            let leaf = builder.small(0)?;
            let mut left = leaf;
            let mut right = builder.float(0.0)?;
            for _ in 0..8_192 {
                left = builder.tuple(&[left, leaf])?;
                right = builder.tuple(&[right, leaf])?;
            }
            builder.tuple(&[left, right])
        },
        |left, right| {
            assert_eq!(left.arithmetic_cmp(&right), Ok(TermOrdering::Equal));
            assert_eq!(left.total_cmp(&right), Ok(TermOrdering::Less));
        },
    );
}

#[test]
fn borrowed_order_scratch_refusal_leaves_both_operands_readable() {
    with_pair(
        |builder| {
            let one = builder.small(1)?;
            let two = builder.small(2)?;
            let left = builder.tuple(&[one, two])?;
            let right = builder.tuple(&[one, two])?;
            builder.tuple(&[left, right])
        },
        |left, right| {
            {
                let _fault = super::super::exact_equality::refuse_stack_reservations();
                assert_eq!(
                    left.total_cmp(&right),
                    Err(RegionSetTermProjectionRejection::Allocation)
                );
                assert_eq!(
                    left.arithmetic_cmp(&right),
                    Err(RegionSetTermProjectionRejection::Allocation)
                );
            }
            assert_eq!(left.total_cmp(&right), Ok(TermOrdering::Equal));
            assert_eq!(left.arithmetic_cmp(&right), Ok(TermOrdering::Equal));
        },
    );
}

#[test]
fn borrowed_order_joins_resident_fragment_and_activated_store_sources() {
    use Shape::*;
    for width in [2, 40] {
        let domain = Domain::new();
        let map = |last: i32, loose| {
            EtfTerm::Map(
                (0..width)
                    .rev()
                    .map(|index| {
                        (
                            EtfTerm::Tuple(vec![EtfTerm::Integer(index)]),
                            if loose {
                                EtfTerm::Float(
                                    erly_etf::EtfFloat::try_from(if index == width - 1 {
                                        last
                                    } else {
                                        index
                                    }
                                        as f64)
                                    .unwrap(),
                                )
                            } else {
                                EtfTerm::Integer(if index == width - 1 { last } else { index })
                            },
                        )
                    })
                    .collect(),
            )
        };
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
                .unwrap()
        };
        let integers = activate(&map(width - 1, false), 1);
        let floats = activate(&map(width - 1, true), 2);
        let changed = activate(&map(width, true), 3);
        let integers = integers.select_role(&integers.roles()[0]).unwrap();
        let floats = floats.select_role(&floats.roles()[0]).unwrap();
        let changed = changed.select_role(&changed.roles()[0]).unwrap();
        let shape = Map((0..width)
            .map(|index| {
                (
                    Tuple(vec![Small(i64::from(index))]),
                    Small(i64::from(index)),
                )
            })
            .collect());
        with_pair_in(
            &domain,
            |builder| {
                let resident = stage(builder, &shape)?;
                builder.tuple(&[resident, resident])
            },
            |resident, _| {
                integers
                    .with_term_ref(|integer| {
                        floats
                            .with_term_ref(|float| {
                                assert_eq!(integer.total_cmp(&float), Ok(TermOrdering::Less));
                                assert_eq!(integer.arithmetic_cmp(&float), Ok(TermOrdering::Equal));
                                assert_eq!(
                                    resident.total_cmp_activated(&integer),
                                    Ok(TermOrdering::Equal)
                                );
                                assert_eq!(
                                    resident.arithmetic_cmp_activated(&float),
                                    Ok(TermOrdering::Equal)
                                );
                            })
                            .unwrap();
                    })
                    .unwrap();
                changed
                    .with_term_ref(|changed| {
                        assert_eq!(
                            resident.arithmetic_cmp_activated(&changed),
                            Ok(TermOrdering::Less)
                        );
                    })
                    .unwrap();
            },
        );
    }
}

fn stage_native_atom_map<'build>(
    builder: &mut TermBuilder<'build>,
    names: &[Atom],
    first: i64,
    last: i64,
    loose: bool,
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    let mut pairs = Vec::new();
    for (index, name) in names.iter().enumerate() {
        let value = if index == 0 {
            first
        } else if index + 1 == names.len() {
            last
        } else {
            0
        };
        let value = if loose {
            builder.float(value as f64)?
        } else {
            builder.small(value)?
        };
        pairs.push((name.clone(), value));
    }
    builder.ordered_atom_map(&pairs)
}

#[test]
fn borrowed_order_wide_native_flat_and_store_maps_keep_name_order() {
    use TermOrdering::*;
    for width in [33, 256] {
        let domain = Domain::new();
        let names = (0..width)
            .map(|index| {
                Atom::from_utf8(format!("wide_order_{width}_{index:03}").as_bytes()).unwrap()
            })
            .collect::<Vec<_>>();
        for name in names.iter().rev() {
            atom_registry::intern_atom(name);
        }
        let first = atom_registry::intern_atom(&names[0]);
        let last = atom_registry::intern_atom(&names[width - 1]);
        assert!(first.index() > last.index());
        assert!(first.atom().as_str() < last.atom().as_str());
        let literal = |first, last| {
            EtfTerm::Map(
                names
                    .iter()
                    .enumerate()
                    .map(|(index, key)| {
                        (
                            EtfTerm::Atom(key.clone()),
                            EtfTerm::Float(
                                erly_etf::EtfFloat::try_from(if index == 0 {
                                    first
                                } else if index + 1 == width {
                                    last
                                } else {
                                    0.0
                                })
                                .unwrap(),
                            ),
                        )
                    })
                    .collect(),
            )
        };
        let store = domain
            .lease
            .activate_module_literal_image(
                &[ModuleLiteralInput::etf(&literal(1.0, 100.0))],
                crate::ModuleLiteralActivationIdentity::new(
                    NonZeroU64::new(1).unwrap(),
                    NonZeroU64::new(1).unwrap(),
                ),
                |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
            )
            .unwrap();
        let store = store.select_role(&store.roles()[0]).unwrap();
        with_pair_in(
            &domain,
            |builder| {
                let left = stage_native_atom_map(builder, &names, 1, 100, false)?;
                let right = stage_native_atom_map(builder, &names, 1, 100, true)?;
                builder.tuple(&[left, right])
            },
            |left, right| {
                let source = left.semantic_source().unwrap();
                let SemanticValue::Object(LiveSemanticObject::Resident(
                    LiveResidentSemanticObject::Descriptor(reference),
                )) = source.root_value().unwrap()
                else {
                    panic!("native map remains a resident descriptor");
                };
                assert_eq!(reference.kind, DescriptorRecordKind::ResidentFlatMap);
                assert_eq!(left.total_cmp(&right), Ok(Less));
                assert_eq!(left.arithmetic_cmp(&right), Ok(Equal));
                assert_eq!(right.arithmetic_cmp(&left), Ok(Equal));
                store
                    .with_term_ref(|store| {
                        let SemanticValue::Object(object) = store.root_value().unwrap() else {
                            panic!("activated map");
                        };
                        assert!(
                            store.borrowed_exact_map_store(object).unwrap().is_some(),
                            "the mixed operand is an actual Store"
                        );
                        assert_eq!(left.total_cmp_activated(&store), Ok(Less));
                        assert_eq!(left.arithmetic_cmp_activated(&store), Ok(Equal));
                    })
                    .unwrap();
                {
                    let _fault = super::super::exact_equality::refuse_stack_reservations();
                    assert_eq!(
                        left.arithmetic_cmp(&right),
                        Err(RegionSetTermProjectionRejection::Allocation)
                    );
                }
                assert_eq!(left.arithmetic_cmp(&right), Ok(Equal));
            },
        );
        with_pair_in(
            &domain,
            |builder| {
                let left = stage_native_atom_map(builder, &names, 1, 100, false)?;
                let right = stage_native_atom_map(builder, &names, 2, -100, false)?;
                builder.tuple(&[left, right])
            },
            |left, right| {
                // Atom-index order would inspect the opposing last value first.
                assert_eq!(left.arithmetic_cmp(&right), Ok(Less));
                assert_eq!(right.arithmetic_cmp(&left), Ok(Greater));
            },
        );
        let mut different_keys = names.clone();
        different_keys[width - 1] =
            Atom::from_utf8(format!("wide_order_{width}_{width:03}").as_bytes()).unwrap();
        with_pair_in(
            &domain,
            |builder| {
                let left = stage_native_atom_map(builder, &names, 99, 0, false)?;
                let right = stage_native_atom_map(builder, &different_keys, -99, 0, false)?;
                builder.tuple(&[left, right])
            },
            |left, right| {
                assert_eq!(
                    left.arithmetic_cmp(&right),
                    Ok(Less),
                    "all keys precede the opposing first value"
                );
                assert_eq!(right.arithmetic_cmp(&left), Ok(Greater));
            },
        );
        with_pair_in(
            &domain,
            |builder| {
                let left = stage_native_atom_map(builder, &names, 1, 100, false)?;
                let right = stage_native_atom_map(builder, &names, 1, 100, true)?;
                let high = builder.small(99)?;
                let low = builder.small(-99)?;
                let budget = || {
                    CanonicalMapBuildBudget::new(
                        1,
                        8,
                        100_000_000,
                        MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES,
                    )
                };
                let left = builder.canonical_map(&[(left, high)], budget())?;
                let right = builder.canonical_map(&[(right, low)], budget())?;
                builder.tuple(&[left, right])
            },
            |left, right| {
                // A wide map used as a key retains total mode for all its values.
                assert_eq!(left.arithmetic_cmp(&right), Ok(Less));
                assert_eq!(right.arithmetic_cmp(&left), Ok(Greater));
            },
        );
    }
}

#[test]
fn borrowed_order_partial_atom_run_preserves_other_canonical_families() {
    let names = (0..40)
        .map(|index| Atom::from_utf8(format!("partial_order_{index:03}").as_bytes()).unwrap())
        .collect::<Vec<_>>();
    for name in names.iter().rev() {
        atom_registry::intern_atom(name);
    }
    with_pair(
        |builder| {
            let mut sides = Vec::new();
            for right in [false, true] {
                let prefix = builder.small(-1)?;
                let suffix = builder.tuple(&[])?;
                let zero = builder.small(0)?;
                let mut pairs = vec![(prefix, zero)];
                for (index, name) in names.iter().enumerate() {
                    let key = builder.atom(name.clone())?;
                    let value = if index == 0 {
                        if right { 2 } else { 1 }
                    } else if index == 39 {
                        if right { -100 } else { 100 }
                    } else {
                        0
                    };
                    pairs.push((key, builder.small(value)?));
                }
                pairs.push((suffix, zero));
                sides.push(builder.canonical_map(
                    &pairs,
                    CanonicalMapBuildBudget::new(
                        42,
                        42 * 42,
                        100_000_000,
                        MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES,
                    ),
                )?);
            }
            builder.tuple(&sides)
        },
        |left, right| {
            assert_eq!(left.total_cmp(&right), Ok(TermOrdering::Less));
            assert_eq!(right.total_cmp(&left), Ok(TermOrdering::Greater));
            assert_eq!(left.arithmetic_cmp(&right), Ok(TermOrdering::Less));
        },
    );
}
