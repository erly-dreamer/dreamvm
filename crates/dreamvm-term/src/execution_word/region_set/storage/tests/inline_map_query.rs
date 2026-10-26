//! Bounded inline map queries against structural truth and the Store's hash.
//!
//! Flat maps and Hybrid HAMT maps (a Store base plus a resident overlay) are
//! built from abstract key shapes. The oracle is membership by structure, so a
//! wrong inline answer cannot hide behind a shared comparator.

use super::inline_exact::properties::{shape, structurally_equal, twin};
use super::inline_exact::{Shape, float, stage};
use super::*;

use crate::execution_word::persistent_map_store::{
    INLINE_EXACT_WORK, InlineWork, semantic_hash_bounded,
};

fn install(domain: &Domain, owner: &mut RegionSetOwner, shapes: &[Shape]) -> Vec<ExecutionWord> {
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

    /// One overlay entry: its routing hash, and its origin descriptor slot.
    struct OverlayEntry {
        hash: u64,
        key: Shape,
        value: i64,
    }

    /// Build a Hybrid HAMT owner: a Store base plus one overlay entry per
    /// `overlay`, then lend the probes. Returns `(owner, map, probe words)`.
    fn fixture(
        domain: &Domain,
        base: &[(Shape, i64)],
        overlay: &[OverlayEntry],
        probes: &[Shape],
    ) -> (RegionSetOwner, ExecutionWord, Vec<ExecutionWord>) {
        fixture_with_numeric_values(domain, base, overlay, probes, false)
    }

    fn fixture_with_numeric_values(
        domain: &Domain,
        base: &[(Shape, i64)],
        overlay: &[OverlayEntry],
        probes: &[Shape],
        float_values: bool,
    ) -> (RegionSetOwner, ExecutionWord, Vec<ExecutionWord>) {
        let store = Arc::new(
            PersistentMapStore::from_hamt_pairs_last_wins(
                domain.vm.clone(),
                base.iter()
                    .map(|(key, value)| {
                        (
                            persistent_root(domain, key),
                            if float_values {
                                persistent_root(
                                    domain,
                                    &super::super::inline_exact::float(*value as f64),
                                )
                            } else {
                                persistent_small(*value)
                            },
                        )
                    })
                    .collect(),
            )
            .unwrap(),
        );
        let token = |slot: u32, offset| ResidentMapOriginToken {
            word: ExecutionWord::external(ExternalKind::Boxed, slot, offset).unwrap(),
            generation: DescriptorSlotGeneration::INITIAL,
        };
        let mut map = ResidentMapOriginOverlay::empty().map.clone();
        for (index, entry) in overlay.iter().enumerate() {
            let slot = u32::try_from(index + 1).unwrap();
            map = match map.insert(
                MapKeyHash64::from_raw(entry.hash),
                token(slot, ResidentMapOriginDescriptor::KEY_OFFSET),
                token(slot, ResidentMapOriginDescriptor::VALUE_OFFSET),
                InsertPolicy::Put,
                &TokenSemantics,
                &mut (),
                &TokenIdentity,
            ) {
                Ok(mutation) => mutation.map,
                Err(_) => panic!("the overlay entry must insert"),
            };
        }
        let origins = Arc::new(ResidentMapOriginOverlay::hybrid_for_test(map));
        let forest = Arc::new(PersistentSemanticForest::from_store(Arc::clone(&store)).unwrap());
        let descriptor = FreshHamtDescriptorInput {
            slot_index: overlay.len(),
            descriptor: Some(HamtDescriptor::relocated(
                store,
                HamtSemanticAuthority::Hybrid {
                    plan: Arc::clone(forest.semantic_plan()),
                },
                origins,
                BinaryLeaseGeneration::Young,
            )),
        };
        let mut owner = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young: FreshDirectInput::empty(),
                old: FreshDirectInput::empty(),
                resident_descriptors: overlay
                    .iter()
                    .map(|_| {
                        Some(ResidentDescriptorInput::MapOrigin(
                            ResidentMapOriginDescriptor::new([
                                ExecutionWord::nil(),
                                ExecutionWord::nil(),
                            ]),
                        ))
                    })
                    .collect::<Vec<_>>()
                    .into_boxed_slice(),
                hamt_descriptors: vec![descriptor].into_boxed_slice(),
                descriptor_capacity: overlay.len()
                    + 1
                    + 64
                    + if float_values { overlay.len() } else { 0 },
            },
        )
        .unwrap();
        let mut shapes = overlay
            .iter()
            .map(|entry| entry.key.clone())
            .collect::<Vec<_>>();
        if float_values {
            shapes.extend(
                overlay
                    .iter()
                    .map(|entry| super::super::inline_exact::float(entry.value as f64)),
            );
        }
        let probe_start = shapes.len();
        shapes.extend(probes.iter().cloned());
        let words = install(domain, &mut owner, &shapes);
        for (index, entry) in overlay.iter().enumerate() {
            let slot = NonZeroU32::new(u32::try_from(index + 1).unwrap()).unwrap();
            owner
                .overwrite_descriptor_child_for_test(slot, 0, words[index])
                .unwrap();
            owner
                .overwrite_descriptor_child_for_test(
                    slot,
                    1,
                    if float_values {
                        words[overlay.len() + index]
                    } else {
                        ExecutionWord::small(entry.value).unwrap()
                    },
                )
                .unwrap();
        }
        let map = external_word(u32::try_from(overlay.len() + 1).unwrap());
        (owner, map, words[probe_start..].to_vec())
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
    fn synchronous_exact_reconciles_hybrid_partitions_and_mixed_nested_map_keys() {
        let domain = Domain::new();
        let pairs = (0..40)
            .map(|index| {
                (
                    Shape::Map(vec![(Shape::Small(index), Shape::Small(index + 1))]),
                    index,
                )
            })
            .collect::<Vec<_>>();
        let overlay = |start: usize| {
            pairs[start..]
                .iter()
                .map(|(key, value)| OverlayEntry {
                    hash: hash_of(&domain, key),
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
        let (left, left_word, probes) = fixture(&domain, &pairs[..32], &overlay(32), &[flat]);
        let (right, right_word, _) = fixture(&domain, &pairs[..20], &overlay(20), &[]);
        assert!(exact_pair(&left, left_word, &right, right_word));
        assert!(exact_pair(&right, right_word, &left, left_word));
        assert!(exact_pair(&left, probes[0], &right, right_word));
        assert!(exact_pair(&right, right_word, &left, probes[0]));
        let mut changed = overlay(20);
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
        let entries = |reversed: bool| {
            (0..4)
                .map(|ordinal| {
                    let key = if reversed { 3 - ordinal } else { ordinal };
                    OverlayEntry {
                        hash: 7,
                        key: Shape::Small(key),
                        value: key + 100,
                    }
                })
                .collect::<Vec<_>>()
        };
        let (left, left_word, _) = fixture(&domain, &[], &entries(false), &[]);
        let (right, right_word, _) = fixture(&domain, &[], &entries(true), &[]);
        assert!(exact_pair(&left, left_word, &right, right_word));
        assert!(exact_pair(&right, right_word, &left, left_word));
        let mut changed = entries(true);
        changed.last_mut().unwrap().value = -1;
        let (unequal, unequal_word, _) = fixture(&domain, &[], &changed, &[]);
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
    fn synchronous_equivalent_reconciles_hybrid_partitions_and_mixed_maps() {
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
            let overlay = |start: usize| {
                pairs[start..]
                    .iter()
                    .map(|(key, value)| OverlayEntry {
                        hash: hash_of(&domain, key),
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
                fixture(&domain, &pairs[..left_split], &overlay(left_split), &[flat]);
            let (right, right_word, _) =
                fixture_with_numeric_values(&domain, &pairs[..2], &overlay(2), &[], true);
            assert!(equivalent_pair(&left, left_word, &right, right_word));
            assert!(equivalent_pair(&right, right_word, &left, left_word));
            assert!(equivalent_pair(&left, probes[0], &right, right_word));
            assert!(equivalent_pair(&right, right_word, &left, probes[0]));
            assert!(!exact_pair(&left, left_word, &right, right_word));
            let mut changed = overlay(2);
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
        let entries = |reversed: bool| {
            (0..4)
                .map(|ordinal| {
                    let key = if reversed { 3 - ordinal } else { ordinal };
                    OverlayEntry {
                        hash: 7,
                        key: match key {
                            2 => super::super::inline_exact::float(1.0),
                            3 => Shape::Small(2),
                            _ => Shape::Small(key),
                        },
                        value: key + 100,
                    }
                })
                .collect::<Vec<_>>()
        };
        let (left, left_word, _) = fixture(&domain, &[], &entries(false), &[]);
        let (right, right_word, _) =
            fixture_with_numeric_values(&domain, &[], &entries(true), &[], true);
        assert!(equivalent_pair(&left, left_word, &right, right_word));
        assert!(equivalent_pair(&right, right_word, &left, left_word));
        assert!(!exact_pair(&left, left_word, &right, right_word));
        let mut changed = entries(true);
        changed.last_mut().unwrap().value = -1;
        let (unequal, unequal_word, _) =
            fixture_with_numeric_values(&domain, &[], &changed, &[], true);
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

    fn assert_hybrid(owner: &RegionSetOwner, word: ExecutionWord, base: usize, overlay: usize) {
        let descriptor = owner.map_update_hamt_descriptor(word).unwrap();
        assert!(matches!(
            descriptor.semantic,
            HamtSemanticAuthority::Hybrid { .. }
        ));
        assert_eq!(descriptor.store.len(), base);
        assert_eq!(descriptor.origins.len(), overlay);
    }

    #[test]
    fn borrowed_order_hybrid_compares_all_base_and_overlay_keys_before_values() {
        use core::cmp::Ordering::Less;
        let domain = Domain::new();
        let entry = |key, value| OverlayEntry {
            hash: hash_of(&domain, &Shape::Small(key)),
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
            let right_overlay = if change_base { 3 } else { 5 };
            let flat = Shape::Map(vec![
                (Shape::Small(1), Shape::Small(-900)),
                (Shape::Small(2), Shape::Small(0)),
                (Shape::Small(right_base), Shape::Small(0)),
                (Shape::Small(right_overlay), Shape::Small(0)),
            ]);
            let (right, right_word, probes) = fixture(
                &domain,
                &[(Shape::Small(2), 0), (Shape::Small(right_base), 0)],
                &[entry(1, -900), entry(right_overlay, 0)],
                &[flat],
            );
            assert_hybrid(&left, left_word, 2, 2);
            assert_hybrid(&right, right_word, 2, 2);
            assert_order_pair(&left, left_word, &right, right_word, Less, Less);
            assert_order_pair(&left, left_word, &right, probes[0], Less, Less);
            left.close();
            right.close();
        }
    }

    #[test]
    fn borrowed_order_hybrid_sorts_values_and_restores_arithmetic_mode() {
        use core::cmp::Ordering::{Equal, Less};
        let domain = Domain::new();
        let pairs = (0..8)
            .map(|key| (Shape::Small(key), key))
            .collect::<Vec<_>>();
        let overlay = |start: usize| {
            pairs[start..]
                .iter()
                .rev()
                .map(|(key, value)| OverlayEntry {
                    hash: hash_of(&domain, key),
                    key: key.clone(),
                    value: *value,
                })
                .collect::<Vec<_>>()
        };
        let (left, left_word, _) = fixture(&domain, &pairs[..4], &overlay(4), &[]);
        let (right, right_word, _) =
            fixture_with_numeric_values(&domain, &pairs[..2], &overlay(2), &[], true);
        assert_hybrid(&left, left_word, 4, 4);
        assert_hybrid(&right, right_word, 2, 6);
        assert_order_pair(&left, left_word, &right, right_word, Less, Equal);
        // The least differing value is in the base on the left and overlay
        // on the right. A later value differs in the opposite direction.
        let mut changed = overlay(2);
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
    fn borrowed_order_hybrid_keeps_numeric_keys_exact_in_arithmetic_mode() {
        use core::cmp::Ordering::Less;
        let domain = Domain::new();
        let entry = |key: Shape, value| OverlayEntry {
            hash: hash_of(&domain, &key),
            key,
            value,
        };
        let base = [(Shape::Small(0), 100)];
        let (left, left_word, _) = fixture(&domain, &base, &[entry(Shape::Small(1), 900)], &[]);
        let (right, right_word, _) = fixture(&domain, &base, &[entry(float(1.0), -900)], &[]);
        assert_hybrid(&left, left_word, 1, 1);
        assert_hybrid(&right, right_word, 1, 1);
        assert_order_pair(&left, left_word, &right, right_word, Less, Less);
        left.close();
        right.close();
    }

    #[test]
    fn borrowed_order_hybrid_base_replacement_does_not_duplicate_the_key() {
        use core::cmp::Ordering::Equal;
        let domain = Domain::new();
        let (mut owner, source, probes) = fixture(
            &domain,
            &[(Shape::Small(1), -100)],
            &[OverlayEntry {
                hash: hash_of(&domain, &Shape::Small(3)),
                key: Shape::Small(3),
                value: 30,
            }],
            &[Shape::Map(vec![
                (Shape::Small(1), Shape::Small(7)),
                (Shape::Small(3), Shape::Small(30)),
            ])],
        );
        assert_hybrid(&owner, source, 1, 1);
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
        assert_hybrid(&owner, roots[1], 0, 2);
        assert_order_pair(&owner, roots[1], &owner, roots[0], Equal, Equal);
        owner.close();
    }

    #[derive(Debug, PartialEq)]
    enum Truth {
        Overlay(i64),
        Base,
        Absent,
    }

    fn check(base: Vec<Shape>, overlay: Vec<Shape>, collide: bool) {
        let base = distinct(base);
        let overlay = distinct(overlay);
        let probes = probes(&[base.clone(), overlay.clone()].concat());
        let domain = Domain::new();
        let shared_hash = overlay.first().map(|key| hash_of(&domain, key));
        let entries = overlay
            .iter()
            .enumerate()
            .map(|(index, key)| OverlayEntry {
                // Overlay keys that really collide share one routing hash,
                // so the collision node holds several distinct keys.
                hash: if collide {
                    shared_hash.unwrap()
                } else {
                    hash_of(&domain, key)
                },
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
            // With a forced shared hash, only the first overlay key routes
            // by its own hash; a colliding stranger is reachable solely
            // through its own (different) hash and must be Absent.
            let routed = |key: &Shape| {
                !collide || overlay.first().is_some_and(|f| structurally_equal(f, key))
            };
            let truth = if let Some(index) = position(&overlay, probe)
                && routed(probe)
            {
                Truth::Overlay(1_000 + index as i64)
            } else if position(&base, probe).is_some() {
                Truth::Base
            } else {
                Truth::Absent
            };
            let observed = query(&owner, map, *word);
            let ok = match (&observed, &truth) {
                (RegionSetInlineMapQuery::Present(Some(value)), Truth::Overlay(v)) => {
                    *value == ExecutionWord::small(*v).unwrap()
                }
                (RegionSetInlineMapQuery::Present(None), Truth::Base)
                | (RegionSetInlineMapQuery::Absent, Truth::Absent) => true,
                _ => false,
            };
            assert!(ok, "{observed:?} but truth is {truth:?} for {probe:?}");
        }
        owner.close();
    }

    #[test]
    fn detached_store_maps_decide_without_an_overlay() {
        use Shape::*;
        let domain = Domain::new();
        let base = vec![
            Small(1),
            Atom(1),
            Tuple(vec![Small(3), Atom(2)]),
            Bin(vec![7; 70]),
            float(-0.0),
        ];
        let store = Arc::new(
            PersistentMapStore::from_hamt_pairs_last_wins(
                domain.vm.clone(),
                base.iter()
                    .enumerate()
                    .map(|(index, key)| {
                        (
                            persistent_root(&domain, key),
                            persistent_small(index as i64),
                        )
                    })
                    .collect(),
            )
            .unwrap(),
        );
        let mut owner =
            RegionSetOwner::build(&domain.lease, hamt_only_input(&store, 1, 1 + 64)).unwrap();
        let probes = probes(&base);
        let words = install(&domain, &mut owner, &probes);
        for (probe, word) in probes.iter().zip(&words) {
            let expected = position(&base, probe).is_some();
            let observed = query(&owner, external_word(1), *word);
            match (observed, expected) {
                (RegionSetInlineMapQuery::Present(None), true)
                | (RegionSetInlineMapQuery::Absent, false) => {}
                (observed, expected) => {
                    panic!("{observed:?} but membership is {expected} for {probe:?}")
                }
            }
        }
        owner.close();
    }

    #[test]
    fn hash_array_map_words_compare_by_word_without_projecting_their_descriptor() {
        use Shape::*;
        let domain = Domain::new();
        let base = vec![Small(1), Atom(1)];
        let store = Arc::new(
            PersistentMapStore::from_hamt_pairs_last_wins(
                domain.vm.clone(),
                base.iter()
                    .enumerate()
                    .map(|(index, key)| {
                        (
                            persistent_root(&domain, key),
                            persistent_small(index as i64),
                        )
                    })
                    .collect(),
            )
            .unwrap(),
        );
        let mut owner =
            RegionSetOwner::build(&domain.lease, hamt_only_input(&store, 1, 1 + 64)).unwrap();
        let words = install(&domain, &mut owner, &probes(&base));
        let map = external_word(1);
        // `erts_debug:same/2` on a hash-array map and any other value: the
        // words differ, and only a PID or Port descriptor is ever projected.
        for other in &words {
            let same = owner
                .with_owner_term_ref_pair(map, *other, |left, right| left.same_tagged_word(&right))
                .unwrap();
            assert_eq!(same, Ok(false));
        }
        owner.close();
    }

    #[test]
    fn base_overlay_and_absent_keys_are_decided_exactly() {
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
            false,
        );
    }

    #[test]
    fn overlay_shadows_an_equal_base_key() {
        use Shape::*;
        check(
            vec![Small(1), Tuple(vec![Atom(1)])],
            vec![Small(1), Tuple(vec![Atom(1)])],
            false,
        );
    }

    #[test]
    fn overlay_collision_node_walks_distinct_keys_in_order() {
        use Shape::*;
        check(
            vec![Small(5)],
            vec![Small(1), Tuple(vec![Small(1)]), float(1.0), Bin(vec![1])],
            true,
        );
    }

    #[test]
    fn key_larger_than_the_work_bound_is_undecided() {
        let domain = Domain::new();
        let huge = Shape::List(vec![Shape::Small(1); 5_000]);
        let (owner, map, words) = fixture(
            &domain,
            &[(Shape::Small(1), 1)],
            &[],
            std::slice::from_ref(&huge),
        );
        assert_eq!(
            query(&owner, map, words[0]),
            RegionSetInlineMapQuery::Undecided
        );
        owner.close();
    }

    #[test]
    fn inline_hash_matches_the_store_and_the_engine() {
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
                    let mut work = InlineWork::new(INLINE_EXACT_WORK);
                    semantic_hash_bounded(&literal, literal.root_value().unwrap(), &mut work)
                        .unwrap()
                })
                .unwrap();
            assert_eq!(inline, Some(stored), "literal key {key:?}");
        });
    }

    /// A literal key finds, or proves absent, entries of a Detached Store map.
    #[test]
    fn literal_keys_query_a_store_map_exactly() {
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
        let store = Arc::new(
            PersistentMapStore::from_hamt_pairs_last_wins(
                domain.vm.clone(),
                base.iter()
                    .enumerate()
                    .map(|(index, key)| {
                        (
                            persistent_root(&domain, key),
                            persistent_small(index as i64),
                        )
                    })
                    .collect(),
            )
            .unwrap(),
        );
        let owner =
            RegionSetOwner::build(&domain.lease, hamt_only_input(&store, 1, 1 + 64)).unwrap();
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
                .with_owner_term_ref(external_word(1), |map| {
                    selection
                        .with_term_ref(|literal| {
                            map.exact_map_query_bounded(RegionSetInlineMapKey::Activated(&literal))
                        })
                        .unwrap()
                })
                .unwrap();
            match (observed, position(&base, probe).is_some()) {
                (RegionSetInlineMapQuery::Present(None), true)
                | (RegionSetInlineMapQuery::Absent, false) => {}
                (observed, expected) => {
                    panic!("{observed:?} but membership is {expected} for literal {probe:?}")
                }
            }
        }
        owner.close();
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(120))]

        #[test]
        fn generated_hybrid_maps_agree_with_structural_membership(
            base in proptest::collection::vec(shape(), 0..5),
            overlay in proptest::collection::vec(shape(), 0..4),
        ) {
            let base: Vec<_> = base.into_iter().filter(|s| !has_map(s)).collect();
            let overlay: Vec<_> = overlay.into_iter().filter(|s| !has_map(s)).collect();
            check(base, overlay, false);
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
