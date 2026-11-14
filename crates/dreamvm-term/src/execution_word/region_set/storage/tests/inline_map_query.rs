//! Bounded inline map queries against structural truth and the Store's hash.
//!
//! Canonical resident maps are built from abstract key shapes. The oracle is
//! membership by structure, so a wrong answer cannot hide behind a comparator.

use super::inline_exact::properties::{shape, structurally_equal, twin};
use super::inline_exact::{Shape, float, stage};
use super::*;

use crate::execution_word::persistent_map_store::{
    INLINE_EXACT_WORK, InlineWork, semantic_hash_bounded,
};

pub(super) fn install(
    domain: &Domain,
    owner: &mut RegionSetOwner,
    shapes: &[Shape],
) -> Vec<ExecutionWord> {
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let items = shapes
            .iter()
            .map(|shape| stage(builder, shape))
            .collect::<Result<Vec<_>, _>>()?;
        let tuple = builder.tuple(&items)?;
        builder.select_result(tuple)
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
            (0..shapes.len())
                .map(|index| {
                    tuple
                        .with_tuple_element(index, |item| item.word)
                        .unwrap()
                        .unwrap()
                })
                .collect()
        })
        .unwrap()
}

fn persistent_root(domain: &Domain, shape: &Shape) -> PersistentRoot {
    match shape {
        Shape::Small(value) => return persistent_small(*value),
        Shape::Nil => return PersistentRoot::inline(PortableImmediate::nil()),
        Shape::Tuple(items) if items.is_empty() => {
            return PersistentRoot::inline(PortableImmediate::empty_tuple());
        }
        Shape::List(items) if items.is_empty() => {
            return PersistentRoot::inline(PortableImmediate::nil());
        }
        Shape::Atom(index) => {
            return PersistentRoot::inline(PortableImmediate::atom(Atom::known(&format!(
                "inline_atom_{index}"
            ))));
        }
        _ => {}
    }
    let mut owner = RegionSetOwner::build(&domain.lease, FreshB5Input::empty()).unwrap();
    let words = install(domain, &mut owner, std::slice::from_ref(shape));
    let detached = owner
        .detach_fragment_root_batch_for_test(&domain.lease, &words)
        .result
        .unwrap();
    let shared = detached.fragment.into_shared().unwrap();
    let root = PersistentRoot::from_fragment_group(shared.publish_roots().unwrap(), 0).unwrap();
    drop(shared);
    owner.close();
    root
}

fn query(
    owner: &RegionSetOwner,
    map: ExecutionWord,
    key: ExecutionWord,
) -> RegionSetInlineMapQuery {
    owner
        .with_owner_term_ref_pair(map, key, |map, key| {
            map.exact_map_query_bounded(RegionSetInlineMapKey::Resident(&key))
        })
        .unwrap()
}

/// Keep the first of each structurally equal run, so keys are distinct.
fn distinct(shapes: Vec<Shape>) -> Vec<Shape> {
    let mut kept: Vec<Shape> = Vec::new();
    for shape in shapes {
        if !kept.iter().any(|seen| structurally_equal(seen, &shape)) {
            kept.push(shape);
        }
    }
    kept
}

fn position(keys: &[Shape], probe: &Shape) -> Option<usize> {
    keys.iter().position(|key| structurally_equal(key, probe))
}

fn small_value(index: usize) -> Shape {
    Shape::Small(index as i64)
}

/// Probes: every key, its near twin, and a stranger.
fn probes(keys: &[Shape]) -> Vec<Shape> {
    let mut probes = keys.to_vec();
    for key in keys {
        probes.push(twin(key, &mut 0));
    }
    probes.push(Shape::Atom(250));
    probes
}

fn has_map(shape: &Shape) -> bool {
    match shape {
        Shape::Map(_) => true,
        Shape::Tuple(items) | Shape::List(items) => items.iter().any(has_map),
        Shape::Shared(_, leaf) => has_map(leaf),
        _ => false,
    }
}

fn check_flat(keys: Vec<Shape>) {
    let keys = distinct(keys);
    let probes = probes(&keys);
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build(&domain.lease, FreshB5Input::empty()).unwrap();
    let mut shapes = vec![Shape::Map(
        keys.iter()
            .enumerate()
            .map(|(index, key)| (key.clone(), small_value(index)))
            .collect(),
    )];
    shapes.extend(probes.iter().cloned());
    let words = install(&domain, &mut owner, &shapes);
    for (probe, word) in probes.iter().zip(&words[1..]) {
        let expected = position(&keys, probe);
        match (query(&owner, words[0], *word), expected) {
            (RegionSetInlineMapQuery::Present(Some(value)), Some(index)) => {
                assert_eq!(
                    value,
                    ExecutionWord::small(index as i64).unwrap(),
                    "{probe:?}"
                );
            }
            (RegionSetInlineMapQuery::Absent, None) => {}
            (RegionSetInlineMapQuery::Undecided, _) => {
                panic!("a small flat map must decide {probe:?} in {keys:?}")
            }
            (observed, expected) => {
                panic!("{observed:?} but structure says {expected:?} for {probe:?} in {keys:?}")
            }
        }
    }
    owner.close();
}

#[test]
fn flat_maps_decide_presence_and_absence_for_every_key_family() {
    use Shape::*;
    check_flat(vec![
        Small(1),
        float(1.0),
        float(0.0),
        float(-0.0),
        Atom(1),
        Nil,
        Bin(vec![1, 2, 3]),
        Bits(vec![0x80], 1),
        Big(false, vec![0, 1]),
        Big(true, vec![0, 1]),
        Tuple(vec![Small(1), Tuple(vec![Atom(2)])]),
        List(vec![Small(1), float(1.0)]),
    ]);
    check_flat(vec![]);
}

#[test]
fn flat_map_scan_over_the_work_bound_is_undecided() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build(&domain.lease, FreshB5Input::empty()).unwrap();
    // Each key differs from the probe only in its last list element, so a
    // scan pays for the whole list of every earlier key before moving on.
    let keys = (0..30)
        .map(|index| {
            let mut list = vec![Shape::Nil; 39];
            list.push(Shape::Small(index));
            Shape::Tuple(vec![Shape::List(list)])
        })
        .collect::<Vec<_>>();
    let map = Shape::Map(
        keys.iter()
            .enumerate()
            .map(|(index, key)| (key.clone(), small_value(index)))
            .collect(),
    );
    let words = install(
        &domain,
        &mut owner,
        &[map, keys[29].clone(), keys[1].clone()],
    );
    assert_eq!(
        query(&owner, words[0], words[1]),
        RegionSetInlineMapQuery::Undecided
    );
    assert_eq!(
        query(&owner, words[0], words[2]),
        RegionSetInlineMapQuery::Present(Some(ExecutionWord::small(1).unwrap()))
    );
    owner.close();
}

mod hamt {
    use super::*;

    struct AddedEntry {
        key: Shape,
        value: i64,
    }

    fn fixture(
        domain: &Domain,
        base: &[(Shape, i64)],
        added: &[AddedEntry],
        probes: &[Shape],
    ) -> (RegionSetOwner, ExecutionWord, Vec<ExecutionWord>) {
        fixture_with_numeric_values(domain, base, added, probes, false)
    }

    fn fixture_with_numeric_values(
        domain: &Domain,
        base: &[(Shape, i64)],
        added: &[AddedEntry],
        probes: &[Shape],
        float_values: bool,
    ) -> (RegionSetOwner, ExecutionWord, Vec<ExecutionWord>) {
        let value = |value: i64| {
            if float_values {
                super::super::inline_exact::float(value as f64)
            } else {
                Shape::Small(value)
            }
        };
        let pairs = base
            .iter()
            .filter(|(key, _)| {
                !added
                    .iter()
                    .any(|entry| structurally_equal(key, &entry.key))
            })
            .map(|(key, item)| (key.clone(), value(*item)))
            .chain(
                added
                    .iter()
                    .map(|entry| (entry.key.clone(), value(entry.value))),
            )
            .collect();
        let mut shapes = vec![Shape::Map(pairs)];
        shapes.extend(probes.iter().cloned());
        let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let mut words = install(domain, &mut owner, &shapes);
        let map = words.remove(0);
        (owner, map, words)
    }

    fn hash_of(domain: &Domain, key: &Shape) -> u64 {
        persistent_store(domain)
            .map_update_hash_for_test(&persistent_root(domain, key))
            .unwrap()
    }

    fn exact_pair(
        left: &RegionSetOwner,
        left_word: ExecutionWord,
        right: &RegionSetOwner,
        right_word: ExecutionWord,
    ) -> bool {
        left.with_owner_term_ref(left_word, |left| {
            right
                .with_owner_term_ref(right_word, |right| left.exact_equal(&right))
                .unwrap()
                .unwrap()
        })
        .unwrap()
    }

    #[test]
    fn synchronous_exact_reconciles_direct_partitions_and_mixed_nested_map_keys() {
        let domain = Domain::new();
        let pairs = (0..40)
            .map(|index| {
                (
                    Shape::Map(vec![(Shape::Small(index), Shape::Small(index + 1))]),
                    index,
                )
            })
            .collect::<Vec<_>>();
        let added = |start: usize| {
            pairs[start..]
                .iter()
                .map(|(key, value)| AddedEntry {
                    key: key.clone(),
                    value: *value,
                })
                .collect::<Vec<_>>()
        };
        let flat = Shape::Map(
            pairs
                .iter()
                .map(|(key, value)| (key.clone(), Shape::Small(*value)))
                .collect(),
        );
        let (left, left_word, probes) = fixture(&domain, &pairs[..32], &added(32), &[flat]);
        let (right, right_word, _) = fixture(&domain, &pairs[..20], &added(20), &[]);
        assert!(exact_pair(&left, left_word, &right, right_word));
        assert!(exact_pair(&right, right_word, &left, left_word));
        assert!(exact_pair(&left, probes[0], &right, right_word));
        assert!(exact_pair(&right, right_word, &left, probes[0]));
        let mut changed = added(20);
        changed.last_mut().unwrap().value = -1;
        let (unequal, unequal_word, _) = fixture(&domain, &pairs[..20], &changed, &[]);
        assert!(!exact_pair(&left, left_word, &unequal, unequal_word));
        assert!(!exact_pair(&left, probes[0], &unequal, unequal_word));
        left.close();
        right.close();
        unequal.close();
    }

    #[test]
    fn synchronous_exact_retries_colliding_candidate_keys_before_comparing_values() {
        let domain = Domain::new();
        let keys = super::super::map_semantic::canonical_binary_collision_bytes().map(Shape::Bin);
        let expected_hash = hash_of(&domain, &keys[0]);
        assert!(
            keys.iter()
                .all(|key| hash_of(&domain, key) == expected_hash)
        );
        let fillers = (0..33)
            .map(|key| (Shape::Small(key), key))
            .collect::<Vec<_>>();
        let entries = |reversed: bool| {
            let mut entries = keys
                .iter()
                .enumerate()
                .map(|(index, key)| AddedEntry {
                    key: key.clone(),
                    value: index as i64 + 100,
                })
                .collect::<Vec<_>>();
            if reversed {
                entries.reverse();
            }
            entries
        };
        let (left, left_word, _) = fixture(&domain, &fillers, &entries(false), &[]);
        let (right, right_word, _) = fixture(&domain, &fillers, &entries(true), &[]);
        assert!(exact_pair(&left, left_word, &right, right_word));
        assert!(exact_pair(&right, right_word, &left, left_word));
        let mut changed = entries(true);
        changed.last_mut().unwrap().value = -1;
        let (unequal, unequal_word, _) = fixture(&domain, &fillers, &changed, &[]);
        assert!(!exact_pair(&left, left_word, &unequal, unequal_word));
        left.close();
        right.close();
        unequal.close();
    }

    fn equivalent_pair(
        left: &RegionSetOwner,
        left_word: ExecutionWord,
        right: &RegionSetOwner,
        right_word: ExecutionWord,
    ) -> bool {
        left.with_owner_term_ref(left_word, |left| {
            right
                .with_owner_term_ref(right_word, |right| left.equivalent_equal(&right))
                .unwrap()
                .unwrap()
        })
        .unwrap()
    }

    #[test]
    fn synchronous_equivalent_reconciles_direct_partitions_and_mixed_maps() {
        let domain = Domain::new();
        for width in [8, 40] {
            let pairs = (0..width)
                .map(|index| {
                    (
                        Shape::Map(vec![(Shape::Small(index), Shape::Small(index + 1))]),
                        index,
                    )
                })
                .collect::<Vec<_>>();
            let added = |start: usize| {
                pairs[start..]
                    .iter()
                    .map(|(key, value)| AddedEntry {
                        key: key.clone(),
                        value: *value,
                    })
                    .collect::<Vec<_>>()
            };
            let flat = Shape::Map(
                pairs
                    .iter()
                    .map(|(key, value)| (key.clone(), Shape::Small(*value)))
                    .collect(),
            );
            let left_split = if width > 32 { 32 } else { 4 };
            let (left, left_word, probes) =
                fixture(&domain, &pairs[..left_split], &added(left_split), &[flat]);
            let (right, right_word, _) =
                fixture_with_numeric_values(&domain, &pairs[..2], &added(2), &[], true);
            assert!(equivalent_pair(&left, left_word, &right, right_word));
            assert!(equivalent_pair(&right, right_word, &left, left_word));
            assert!(equivalent_pair(&left, probes[0], &right, right_word));
            assert!(equivalent_pair(&right, right_word, &left, probes[0]));
            assert!(!exact_pair(&left, left_word, &right, right_word));
            let mut changed = added(2);
            changed.last_mut().unwrap().value = -1;
            let (unequal, unequal_word, _) =
                fixture_with_numeric_values(&domain, &pairs[..2], &changed, &[], true);
            assert!(!equivalent_pair(&left, left_word, &unequal, unequal_word));
            left.close();
            right.close();
            unequal.close();
        }
    }

    #[test]
    fn synchronous_equivalent_retries_exact_collision_keys_then_restores_value_mode() {
        let domain = Domain::new();
        let keys = super::super::map_semantic::canonical_binary_collision_bytes().map(Shape::Bin);
        let expected_hash = hash_of(&domain, &keys[0]);
        assert!(
            keys.iter()
                .all(|key| hash_of(&domain, key) == expected_hash)
        );
        let fillers = (0..33)
            .map(|key| (Shape::Small(key), key))
            .collect::<Vec<_>>();
        let entries = |reversed: bool| {
            let mut entries = keys
                .iter()
                .enumerate()
                .map(|(index, key)| AddedEntry {
                    key: key.clone(),
                    value: index as i64 + 100,
                })
                .collect::<Vec<_>>();
            if reversed {
                entries.reverse();
            }
            entries
        };
        let (left, left_word, _) = fixture(&domain, &fillers, &entries(false), &[]);
        let (right, right_word, _) =
            fixture_with_numeric_values(&domain, &fillers, &entries(true), &[], true);
        assert!(equivalent_pair(&left, left_word, &right, right_word));
        assert!(equivalent_pair(&right, right_word, &left, left_word));
        assert!(!exact_pair(&left, left_word, &right, right_word));
        let mut changed = entries(true);
        changed.last_mut().unwrap().value = -1;
        let (unequal, unequal_word, _) =
            fixture_with_numeric_values(&domain, &fillers, &changed, &[], true);
        assert!(!equivalent_pair(&left, left_word, &unequal, unequal_word));
        left.close();
        right.close();
        unequal.close();
    }

    fn assert_order_pair(
        left: &RegionSetOwner,
        left_word: ExecutionWord,
        right: &RegionSetOwner,
        right_word: ExecutionWord,
        total: core::cmp::Ordering,
        arithmetic: core::cmp::Ordering,
    ) {
        left.with_owner_term_ref(left_word, |left| {
            right
                .with_owner_term_ref(right_word, |right| {
                    assert_eq!(left.total_cmp(&right), Ok(total));
                    assert_eq!(right.total_cmp(&left), Ok(total.reverse()));
                    assert_eq!(left.arithmetic_cmp(&right), Ok(arithmetic));
                    assert_eq!(right.arithmetic_cmp(&left), Ok(arithmetic.reverse()));
                })
                .unwrap();
        })
        .unwrap();
    }

    #[test]
    fn borrowed_order_direct_compares_all_base_and_added_keys_before_values() {
        use core::cmp::Ordering::Less;
        let domain = Domain::new();
        let entry = |key, value| AddedEntry {
            key: Shape::Small(key),
            value,
        };
        // The first value orders the other way. A later key difference in
        // either partition must still decide the comparison first.
        for change_base in [false, true] {
            let (left, left_word, _) = fixture(
                &domain,
                &[(Shape::Small(2), 0), (Shape::Small(4), 0)],
                &[entry(3, 0), entry(1, 900)],
                &[],
            );
            let right_base = if change_base { 5 } else { 4 };
            let right_added = if change_base { 3 } else { 5 };
            let flat = Shape::Map(vec![
                (Shape::Small(1), Shape::Small(-900)),
                (Shape::Small(2), Shape::Small(0)),
                (Shape::Small(right_base), Shape::Small(0)),
                (Shape::Small(right_added), Shape::Small(0)),
            ]);
            let (right, right_word, probes) = fixture(
                &domain,
                &[(Shape::Small(2), 0), (Shape::Small(right_base), 0)],
                &[entry(1, -900), entry(right_added, 0)],
                &[flat],
            );

            assert_order_pair(&left, left_word, &right, right_word, Less, Less);
            assert_order_pair(&left, left_word, &right, probes[0], Less, Less);
            left.close();
            right.close();
        }
    }

    #[test]
    fn borrowed_order_direct_sorts_values_and_restores_arithmetic_mode() {
        use core::cmp::Ordering::{Equal, Less};
        let domain = Domain::new();
        let pairs = (0..8)
            .map(|key| (Shape::Small(key), key))
            .collect::<Vec<_>>();
        let added = |start: usize| {
            pairs[start..]
                .iter()
                .rev()
                .map(|(key, value)| AddedEntry {
                    key: key.clone(),
                    value: *value,
                })
                .collect::<Vec<_>>()
        };
        let (left, left_word, _) = fixture(&domain, &pairs[..4], &added(4), &[]);
        let (right, right_word, _) =
            fixture_with_numeric_values(&domain, &pairs[..2], &added(2), &[], true);

        assert_order_pair(&left, left_word, &right, right_word, Less, Equal);
        // The least differing value is in the base on the left and added
        // on the right. A later value differs in the opposite direction.
        let mut changed = added(2);
        changed
            .iter_mut()
            .find(|entry| structurally_equal(&entry.key, &Shape::Small(2)))
            .unwrap()
            .value = 3;
        changed
            .iter_mut()
            .find(|entry| structurally_equal(&entry.key, &Shape::Small(7)))
            .unwrap()
            .value = -1;
        let (unequal, unequal_word, _) = fixture(&domain, &pairs[..2], &changed, &[]);
        assert_order_pair(&left, left_word, &unequal, unequal_word, Less, Less);
        left.close();
        right.close();
        unequal.close();
    }

    #[test]
    fn borrowed_order_direct_keeps_numeric_keys_exact_in_arithmetic_mode() {
        use core::cmp::Ordering::Less;
        let domain = Domain::new();
        let entry = |key: Shape, value| AddedEntry { key, value };
        let base = [(Shape::Small(0), 100)];
        let (left, left_word, _) = fixture(&domain, &base, &[entry(Shape::Small(1), 900)], &[]);
        let (right, right_word, _) = fixture(&domain, &base, &[entry(float(1.0), -900)], &[]);

        assert_order_pair(&left, left_word, &right, right_word, Less, Less);
        left.close();
        right.close();
    }

    #[test]
    fn borrowed_order_direct_base_replacement_does_not_duplicate_the_key() {
        use core::cmp::Ordering::Equal;
        let domain = Domain::new();
        let (mut owner, source, probes) = fixture(
            &domain,
            &[(Shape::Small(1), -100)],
            &[AddedEntry {
                key: Shape::Small(3),
                value: 30,
            }],
            &[Shape::Map(vec![
                (Shape::Small(1), Shape::Small(7)),
                (Shape::Small(3), Shape::Small(30)),
            ])],
        );

        let key = ExecutionWord::small(1).unwrap();
        let value = ExecutionWord::small(7).unwrap();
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
                hash_of(&domain, &Shape::Small(1)),
                PreparedMapUpdatePointRoute::FlatReplace {
                    pair: 0,
                    pair_count: 2,
                },
            )
            .unwrap();
        let commit = owner
            .install_prepared_map_update_point(
                &domain.lease,
                81,
                vec![probes[0], source, key, value].into_boxed_slice(),
                receipt,
            )
            .unwrap();
        let RegionSetMapUpdatePointCommit::Changed {
            rewritten_existing_roots: roots,
            ..
        } = commit
        else {
            panic!("the base value must change");
        };

        assert_order_pair(&owner, roots[1], &owner, roots[0], Equal, Equal);
        owner.close();
    }

    #[derive(Debug, PartialEq)]
    enum Truth {
        Added(i64),
        Base(i64),
        Absent,
    }

    fn check(base: Vec<Shape>, added: Vec<Shape>) {
        let base = distinct(base);
        let added = distinct(added);
        let probes = probes(&[base.clone(), added.clone()].concat());
        let domain = Domain::new();
        let entries = added
            .iter()
            .enumerate()
            .map(|(index, key)| AddedEntry {
                key: key.clone(),
                value: 1_000 + index as i64,
            })
            .collect::<Vec<_>>();
        let base_pairs = base
            .iter()
            .enumerate()
            .map(|(index, key)| (key.clone(), index as i64))
            .collect::<Vec<_>>();
        let (owner, map, words) = fixture(&domain, &base_pairs, &entries, &probes);
        for (probe, word) in probes.iter().zip(&words) {
            let truth = if let Some(index) = position(&added, probe) {
                Truth::Added(1_000 + index as i64)
            } else if let Some(index) = position(&base, probe) {
                Truth::Base(index as i64)
            } else {
                Truth::Absent
            };
            let observed = query(&owner, map, *word);
            let ok = match (&observed, &truth) {
                (RegionSetInlineMapQuery::Present(Some(value)), Truth::Added(v)) => {
                    *value == ExecutionWord::small(*v).unwrap()
                }
                (RegionSetInlineMapQuery::Present(Some(value)), Truth::Base(v)) => {
                    *value == ExecutionWord::small(*v).unwrap()
                }
                (RegionSetInlineMapQuery::Absent, Truth::Absent) => true,
                _ => false,
            };
            assert!(ok, "{observed:?} but truth is {truth:?} for {probe:?}");
        }
        owner.close();
    }

    #[test]
    fn direct_hamt_maps_decide_mixed_keys() {
        use Shape::*;
        let mut base = vec![
            Small(1),
            Atom(1),
            Tuple(vec![Small(3), Atom(2)]),
            Bin(vec![7; 70]),
            float(-0.0),
        ];
        base.extend((100..133).map(Small));
        check(base, vec![]);
    }

    #[test]
    fn direct_hamt_words_compare_by_word_without_projecting_children() {
        let domain = Domain::new();
        let base = (0..33)
            .map(|key| (Shape::Small(key), key))
            .collect::<Vec<_>>();
        let probes = vec![Shape::Small(-1), Shape::Atom(1), Shape::Nil];
        let (owner, map, words) = fixture(&domain, &base, &[], &probes);
        for other in words {
            let same = owner
                .with_owner_term_ref_pair(map, other, |left, right| left.same_tagged_word(&right))
                .unwrap();
            assert_eq!(same, Ok(false));
        }
        owner.close();
    }

    #[test]
    fn base_added_and_absent_keys_are_decided_exactly() {
        use Shape::*;
        check(
            vec![
                Small(1),
                float(1.0),
                float(-0.0),
                Atom(1),
                Bin(vec![1, 2, 3]),
                Tuple(vec![Small(1), Atom(2)]),
                List(vec![Small(7), float(7.0)]),
            ],
            vec![Small(2), Tuple(vec![Small(9)]), Bin(vec![9, 9])],
        );
    }

    #[test]
    fn added_shadows_an_equal_base_key() {
        use Shape::*;
        check(
            vec![Small(1), Tuple(vec![Atom(1)])],
            vec![Small(1), Tuple(vec![Atom(1)])],
        );
    }

    #[test]
    fn direct_collision_node_walks_distinct_keys_in_order() {
        let domain = Domain::new();
        let keys = super::super::map_semantic::canonical_binary_collision_bytes().map(Shape::Bin);
        let hash = hash_of(&domain, &keys[0]);
        assert!(keys.iter().all(|key| hash_of(&domain, key) == hash));
        check(
            (0..33).map(Shape::Small).collect(),
            keys.into_iter().collect(),
        );
    }

    #[test]
    fn key_larger_than_the_work_bound_is_undecided() {
        let domain = Domain::new();
        let huge = Shape::List(vec![Shape::Small(1); 5_000]);
        let (owner, map, words) = fixture(
            &domain,
            &(0..33)
                .map(|key| (Shape::Small(key), key))
                .collect::<Vec<_>>(),
            &[],
            std::slice::from_ref(&huge),
        );
        assert_eq!(
            query(&owner, map, words[0]),
            RegionSetInlineMapQuery::Undecided
        );
        owner.close();
    }

    fn fitting_hash_shape() -> impl proptest::strategy::Strategy<Value = Shape> {
        use super::super::inline_exact::properties::leaf;
        use proptest::collection::vec;
        use proptest::prelude::*;
        // At most three conses, or one map and two key tuples, fit both
        // inline banks. Leaf payloads stay below the separate work limit.
        prop_oneof![
            leaf(),
            vec(leaf(), 0..4).prop_map(Shape::Tuple),
            vec(leaf(), 0..4).prop_map(Shape::List),
            vec((leaf(), leaf()), 0..3).prop_map(|pairs| Shape::Map(
                pairs
                    .into_iter()
                    .enumerate()
                    .map(|(index, (key, value))| {
                        (Shape::Tuple(vec![Shape::Small(index as i64), key]), value)
                    })
                    .collect()
            )),
        ]
    }

    #[test]
    fn inline_hash_matches_the_store_and_the_engine() {
        use proptest::prelude::*;
        proptest!(ProptestConfig::with_cases(300), |(key in fitting_hash_shape())| {
            let domain = Domain::new();
            let mut owner = RegionSetOwner::build(&domain.lease, FreshB5Input::empty()).unwrap();
            let words = install(&domain, &mut owner, std::slice::from_ref(&key));
            // Maps are hashed by the engine alone; the Store keys its entries
            // by the hash of their persistent twin, which maps never reach
            // through an inline lookup.
            let stored = (!has_map(&key)).then(|| {
                persistent_store(&domain)
                    .map_update_hash_for_test(&persistent_root(&domain, &key))
                    .unwrap()
            });
            owner
                .with_owner_term_ref(words[0], |term| {
                    let source = term.semantic_source().unwrap();
                    let mut work = InlineWork::new(INLINE_EXACT_WORK);
                    let inline = semantic_hash_bounded(
                        &source,
                        source.root_value().unwrap(),
                        &mut work,
                    )
                    .unwrap();
                    assert_eq!(inline, Some(term.exact_hash().unwrap()), "engine: {key:?}");
                    if let Some(stored) = stored {
                        assert_eq!(inline, Some(stored), "store: {key:?}");
                    }
                })
                .unwrap();
            owner.close();
        });
    }

    #[test]
    fn growing_hash_matches_the_store_and_the_engine() {
        use proptest::prelude::*;
        proptest!(ProptestConfig::with_cases(300), |(key in shape())| {
            let domain = Domain::new();
            let mut owner = RegionSetOwner::build(&domain.lease, FreshB5Input::empty()).unwrap();
            let words = install(&domain, &mut owner, std::slice::from_ref(&key));
            // Maps are hashed by the engine alone; the Store keys its entries
            // by the hash of their persistent twin, which maps never reach
            // through an inline lookup.
            let stored = (!has_map(&key)).then(|| {
                persistent_store(&domain)
                    .map_update_hash_for_test(&persistent_root(&domain, &key))
                    .unwrap()
            });
            owner
                .with_owner_term_ref(words[0], |term| {
                    let source = term.semantic_source().unwrap();
                    let (hash, _) = crate::execution_word::otp_internal_hash::otp_internal_hash_with_workspace(
                        &source,
                        source.root_value().unwrap(),
                        &mut Vec::new(),
                        &mut std::collections::HashMap::new(),
                        true,
                        None,
                    ).unwrap();
                    let inline = Some(hash);
                    assert_eq!(inline, Some(term.exact_hash().unwrap()), "engine: {key:?}");
                    if let Some(stored) = stored {
                        assert_eq!(inline, Some(stored), "store: {key:?}");
                    }
                })
                .unwrap();
            owner.close();
        });
    }

    #[test]
    fn inline_hash_refuses_a_graph_beyond_its_visit_capacity() {
        use Shape::{List, Map, Small, Tuple};
        let key = |ordinal, value| Tuple(vec![Small(ordinal), value]);
        let pair_map = || {
            Map(vec![
                (key(0, Small(0)), Small(0)),
                (key(1, Small(0)), Small(0)),
            ])
        };
        let shape = Map(vec![
            (key(0, List(vec![Small(0), Small(0), pair_map()])), Small(0)),
            (
                key(
                    1,
                    Map(vec![
                        (key(0, List(vec![Small(0), Small(0)])), Small(0)),
                        (key(1, Small(0)), Small(0)),
                    ]),
                ),
                pair_map(),
            ),
        ]);
        let domain = Domain::new();
        let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let words = install(&domain, &mut owner, &[shape]);
        owner
            .with_owner_term_ref(words[0], |term| {
                let source = term.semantic_source().unwrap();
                let mut work = InlineWork::new(INLINE_EXACT_WORK);
                assert_eq!(
                    semantic_hash_bounded(&source, source.root_value().unwrap(), &mut work)
                        .unwrap(),
                    None
                );
                let (hash, report) =
                    crate::execution_word::otp_internal_hash::otp_internal_hash_with_workspace(
                        &source,
                        source.root_value().unwrap(),
                        &mut Vec::new(),
                        &mut std::collections::HashMap::new(),
                        true,
                        None,
                    )
                    .unwrap();
                assert_eq!(report.unique_objects, 17);
                assert_eq!(hash, term.exact_hash().unwrap());
            })
            .unwrap();
        owner.close();
    }

    /// The ETF form of a map-free, bitstring-free shape, as a module literal.
    fn to_etf(shape: &Shape) -> EtfTerm {
        match shape {
            Shape::Small(value) => EtfTerm::Integer(i32::try_from(*value).unwrap()),
            Shape::Float(bits) => {
                EtfTerm::Float(erly_etf::EtfFloat::try_from(f64::from_bits(*bits)).unwrap())
            }
            Shape::Big(negative, limbs) => {
                let mut digits = limbs
                    .iter()
                    .flat_map(|limb| limb.to_le_bytes())
                    .collect::<Vec<_>>();
                while digits.last() == Some(&0) {
                    digits.pop();
                }
                EtfTerm::BigInt(erly_etf::BigInt {
                    sign: if *negative {
                        erly_etf::Sign::Negative
                    } else {
                        erly_etf::Sign::Positive
                    },
                    digits,
                })
            }
            Shape::Atom(index) => EtfTerm::Atom(Atom::known(&format!("inline_atom_{index}"))),
            Shape::Nil => EtfTerm::Nil,
            Shape::Bin(bytes) => EtfTerm::Binary(bytes.clone()),
            Shape::Tuple(items) => EtfTerm::Tuple(items.iter().map(to_etf).collect()),
            Shape::List(items) => EtfTerm::List {
                elements: items.iter().map(to_etf).collect(),
                tail: Box::new(EtfTerm::Nil),
            },
            Shape::Bits(..) | Shape::Map(_) | Shape::Shared(..) => {
                unreachable!("filtered out of literal keys")
            }
        }
    }

    fn has_bits_or_map(shape: &Shape) -> bool {
        match shape {
            Shape::Bits(..) | Shape::Map(_) | Shape::Shared(..) => true,
            Shape::Tuple(items) | Shape::List(items) => items.iter().any(has_bits_or_map),
            _ => false,
        }
    }

    /// Literal (Forest) keys must hash exactly as the Store routes them.
    #[test]
    fn inline_hash_of_a_literal_key_matches_the_store_and_the_engine() {
        use proptest::prelude::*;
        proptest!(ProptestConfig::with_cases(300), |(key in fitting_hash_shape().prop_filter("literal-expressible", |s| !has_bits_or_map(s)))| {
            let domain = Domain::new();
            let stored = persistent_store(&domain)
                .map_update_hash_for_test(&persistent_root(&domain, &key))
                .unwrap();
            let literal = to_etf(&key);
            let inputs = [ModuleLiteralInput::etf(&literal)];
            let cohort = domain
                .lease
                .activate_module_literal_image(&inputs, module_literal_activation_identity(), |atom| {
                    Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom))
                })
                .unwrap();
            let selection = cohort
                .roles()
                .first()
                .and_then(|role| cohort.select_role(role))
                .unwrap();
            let inline = selection
                .with_term_ref(|literal| {
                    let mut work = InlineWork::new(INLINE_EXACT_WORK);
                    semantic_hash_bounded(&literal, literal.root_value().unwrap(), &mut work)
                        .unwrap()
                })
                .unwrap();
            assert_eq!(inline, Some(stored), "literal key {key:?}");
        });
    }

    /// Literal (Forest) keys must hash exactly as the Store routes them.
    #[test]
    fn growing_hash_of_a_literal_key_matches_the_store_and_the_engine() {
        use proptest::prelude::*;
        proptest!(ProptestConfig::with_cases(300), |(key in shape().prop_filter("literal-expressible", |s| !has_bits_or_map(s)))| {
            let domain = Domain::new();
            let stored = persistent_store(&domain)
                .map_update_hash_for_test(&persistent_root(&domain, &key))
                .unwrap();
            let literal = to_etf(&key);
            let inputs = [ModuleLiteralInput::etf(&literal)];
            let cohort = domain
                .lease
                .activate_module_literal_image(&inputs, module_literal_activation_identity(), |atom| {
                    Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom))
                })
                .unwrap();
            let selection = cohort
                .roles()
                .first()
                .and_then(|role| cohort.select_role(role))
                .unwrap();
            let inline = selection
                .with_term_ref(|literal| {
                    let (hash, _) = crate::execution_word::otp_internal_hash::otp_internal_hash_with_workspace(
                        &literal,
                        literal.root_value().unwrap(),
                        &mut Vec::new(),
                        &mut std::collections::HashMap::new(),
                        true,
                        None,
                    ).unwrap();
                    Some(hash)
                })
                .unwrap();
            assert_eq!(inline, Some(stored), "literal key {key:?}");
        });
    }

    /// A literal key finds, or proves absent, entries of a Direct map.
    #[test]
    fn literal_keys_query_a_direct_map_exactly() {
        use Shape::*;
        let domain = Domain::new();
        let base = vec![
            Tuple(vec![Atom(1), Small(7)]),
            Tuple(vec![Big(false, vec![0, 64]), Bin(b"abc".to_vec())]),
            Tuple(vec![Small(1), float(2.0)]),
            float(2.5),
            float(-0.0),
            Big(true, vec![0, 64]),
            Tuple(vec![
                Atom(2),
                Tuple(vec![Atom(3), List(vec![Small(1), Atom(4)])]),
            ]),
        ];
        let mut pairs = base
            .iter()
            .enumerate()
            .map(|(index, key)| (key.clone(), index as i64))
            .collect::<Vec<_>>();
        pairs.extend((100..133).map(|key| (Small(key), key)));
        let (owner, map, _) = fixture(&domain, &pairs, &[], &[]);
        let probes = probes(&base);
        let inputs = probes.iter().map(to_etf).collect::<Vec<_>>();
        let inputs = inputs
            .iter()
            .map(ModuleLiteralInput::etf)
            .collect::<Vec<_>>();
        let cohort = domain
            .lease
            .activate_module_literal_image(&inputs, module_literal_activation_identity(), |atom| {
                Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom))
            })
            .unwrap();
        for (index, probe) in probes.iter().enumerate() {
            let selection = cohort
                .roles()
                .get(index)
                .and_then(|role| cohort.select_role(role))
                .unwrap();
            let observed = owner
                .with_owner_term_ref(map, |map| {
                    selection
                        .with_term_ref(|literal| {
                            map.exact_map_query_bounded(RegionSetInlineMapKey::Activated(&literal))
                        })
                        .unwrap()
                })
                .unwrap();
            match (observed, position(&base, probe)) {
                (RegionSetInlineMapQuery::Present(Some(value)), Some(index)) => {
                    assert_eq!(value, ExecutionWord::small(index as i64).unwrap());
                }
                (RegionSetInlineMapQuery::Absent, None) => {}
                (observed, expected) => {
                    panic!("{observed:?} but membership is {expected:?} for literal {probe:?}")
                }
            }
        }
        owner.close();
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(120))]

        #[test]
        fn generated_direct_maps_agree_with_structural_membership(
            base in proptest::collection::vec(shape(), 0..5),
            added in proptest::collection::vec(shape(), 0..4),
        ) {
            let base: Vec<_> = base.into_iter().filter(|s| !has_map(s)).collect();
            let added: Vec<_> = added.into_iter().filter(|s| !has_map(s)).collect();
            check(base, added);
        }
    }
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(200))]

    #[test]
    fn generated_flat_maps_agree_with_structural_membership(
        keys in proptest::collection::vec(shape(), 0..6),
    ) {
        check_flat(keys.into_iter().filter(|s| !has_map(s)).collect());
    }
}

#[test]
fn activated_compound_map_values_reuse_only_the_current_area_binding() {
    use erly_etf::Term as EtfTerm;
    fn project(
        map: &crate::ActivatedModuleLiteralTermRef<'_>,
        loan: &RegionSetTermReadLoan<'_>,
        key: RegionSetInlineMapKey<'_, '_>,
    ) -> Option<ExecutionWord> {
        // Without the destination loan, the semantic view grants no
        // resident-word authority even when this process has a binding.
        assert_eq!(
            map.exact_map_query_bounded(key),
            ActivatedInlineMapQuery::Present(ActivatedInlineMapValue::Compound)
        );
        match loan.exact_activated_map_query_bounded(map, key) {
            ActivatedInlineMapQuery::Present(ActivatedInlineMapValue::Resident(word)) => Some(word),
            ActivatedInlineMapQuery::Present(ActivatedInlineMapValue::Compound) => None,
            other => panic!("the selected compound key must be present: {other:?}"),
        }
    }
    fn lookup(
        owner: &RegionSetOwner,
        map: &crate::ActivatedModuleLiteralSelection<'_>,
        key: i64,
        literal_key: Option<&crate::ActivatedModuleLiteralSelection<'_>>,
    ) -> Option<ExecutionWord> {
        map.with_term_ref(|map| {
            owner.with_owner_term_read_loan(|loan| match literal_key {
                Some(key) => key
                    .with_term_ref(|key| {
                        project(&map, loan, RegionSetInlineMapKey::Activated(&key))
                    })
                    .unwrap(),
                None => loan
                    .with_term_ref(ExecutionWord::small(key).unwrap(), |key| {
                        project(&map, loan, RegionSetInlineMapKey::Resident(&key))
                    })
                    .unwrap(),
            })
        })
        .unwrap()
    }
    for large in [false, true] {
        let domain = Domain::new();
        let values = [
            EtfTerm::Tuple(vec![EtfTerm::SmallInteger(7)]),
            EtfTerm::List {
                elements: vec![EtfTerm::SmallInteger(8), EtfTerm::SmallInteger(9)],
                tail: Box::new(EtfTerm::Nil),
            },
            EtfTerm::Binary(vec![42; 100]),
            EtfTerm::Map(
                (0..35)
                    .map(|key| (EtfTerm::SmallInteger(key), EtfTerm::SmallInteger(key + 1)))
                    .collect(),
            ),
            EtfTerm::Map(
                (0..35)
                    .map(|key| (EtfTerm::SmallInteger(key), EtfTerm::SmallInteger(key + 1)))
                    .collect(),
            ),
            EtfTerm::Float(erly_etf::EtfFloat::try_from(3.5).unwrap()),
        ];
        let mut pairs = values
            .iter()
            .enumerate()
            .map(|(index, value)| (EtfTerm::SmallInteger(index as u8), value.clone()))
            .collect::<Vec<_>>();
        if large {
            pairs.extend(
                (64..99).map(|key| (EtfTerm::SmallInteger(key), EtfTerm::SmallInteger(key))),
            );
        }
        let mut terms = vec![EtfTerm::Map(pairs)];
        terms.extend((0..values.len()).map(|key| EtfTerm::SmallInteger(key as u8)));
        // Bind one child role only. The map itself is never imported; that
        // one live Area seat covers the remaining original public children.
        let child_role = terms.len();
        terms.push(values[0].clone());
        let activate = |lease: &SchedulerTermLease| {
            let inputs = terms
                .iter()
                .map(ModuleLiteralInput::etf)
                .collect::<Vec<_>>();
            let cohort = lease
                .activate_module_literal_image(
                    &inputs,
                    module_literal_activation_identity(),
                    |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
                )
                .unwrap();
            cohort.enable_literal_area_admission_for_test();
            cohort
        };
        let cohort = activate(&domain.lease);
        let selection = cohort.select_role(&cohort.roles()[0]).unwrap();
        let unrelated = activate(&domain.lease);
        let unrelated_selection = unrelated.select_role(&unrelated.roles()[0]).unwrap();
        let foreign_domain = Domain::new();
        let foreign = activate(&foreign_domain.lease);
        let foreign_selection = foreign.select_role(&foreign.roles()[0]).unwrap();
        let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let other_owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let before = owner_projection_state(&owner);
        for key in 0..values.len() {
            assert_eq!(lookup(&owner, &selection, key as i64, None), None);
        }
        assert_eq!(owner_projection_state(&owner), before);
        let commit = owner
            .install_prepared_same_vm_module_literal_batch(
                &domain.lease,
                Box::new([]),
                prepare_module_literal_batch(&cohort, &[child_role], &domain.lease),
                RegionSetFragmentInstallVHeapBase::default(),
            )
            .unwrap();
        let map_word = owner
            .reused_module_literal_word(&selection)
            .expect("one child import binds the original Area for all public roots");
        assert_ne!(map_word, commit.exported_roots[0]);
        let mut roots = vec![map_word, commit.exported_roots[0]];
        drop(commit.literal_area_admissions);
        let area = owner
            .live_header()
            .unwrap()
            .cold
            .iter()
            .find_map(|slot| match &slot.record {
                ColdRecord::LiteralArea(area) => Some(area.clone()),
                _ => None,
            })
            .unwrap();
        // Closing new admission cannot revoke the binding already owned here.
        area.close_admission();
        for kind in [
            RegionSetCollectionKind::Minor,
            RegionSetCollectionKind::Full,
            RegionSetCollectionKind::Hibernate,
        ] {
            owner
                .compact_stopped_roots(&domain.lease, kind, &mut roots)
                .unwrap();
            let before = owner_projection_state(&owner);
            for key in 0..values.len() {
                let key_word = ExecutionWord::small(key as i64).unwrap();
                let expected = owner.with_owner_term_read_loan(|loan| {
                    loan.with_term_ref_pair(roots[0], key_word, |map, key| {
                        match map.exact_map_query_bounded(RegionSetInlineMapKey::Resident(&key)) {
                            RegionSetInlineMapQuery::Present(Some(word)) => word,
                            other => {
                                panic!("the original Area map must retain its value: {other:?}")
                            }
                        }
                    })
                    .unwrap()
                });
                assert_eq!(
                    lookup(&owner, &selection, key as i64, None),
                    Some(expected),
                    "large={large}, key={key}, collection={kind:?}"
                );
                let literal_key = cohort.select_role(&cohort.roles()[key + 1]).unwrap();
                assert_eq!(
                    lookup(&owner, &selection, key as i64, Some(&literal_key)),
                    Some(expected)
                );
                assert_eq!(lookup(&other_owner, &selection, key as i64, None), None);
                assert_eq!(lookup(&owner, &unrelated_selection, key as i64, None), None);
                assert_eq!(lookup(&owner, &foreign_selection, key as i64, None), None);
            }
            assert_eq!(owner_projection_state(&owner), before);
        }
        selection
            .with_term_ref(|map| {
                owner.with_owner_term_read_loan(|loan| {
                    other_owner
                        .with_owner_term_ref(ExecutionWord::small(0).unwrap(), |key| {
                            assert_eq!(
                                loan.exact_activated_map_query_bounded(
                                    &map,
                                    RegionSetInlineMapKey::Resident(&key)
                                ),
                                ActivatedInlineMapQuery::Undecided
                            );
                        })
                        .unwrap();
                })
            })
            .unwrap();
        roots.clear();
        owner
            .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Full, &mut roots)
            .unwrap();
        assert!(owner.live_header().unwrap().literal_area_slots.is_empty());
        assert_eq!(lookup(&owner, &selection, 0, None), None);
        other_owner.close();
        owner.close();
    }
}
