use super::*;
use core::convert::Infallible;
use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

struct U64Semantics;

struct U64ValueIdentity;

#[derive(Default)]
struct BulkU64Workspace {
    strict_total_calls: usize,
    strict_eq_calls: usize,
    compare_calls: usize,
    armed: bool,
    fail_compare_at: Option<usize>,
}

struct BulkU64Semantics {
    comparator_equal: bool,
}

impl KeySemantics<u64> for BulkU64Semantics {
    type Error = &'static str;
    type Workspace = BulkU64Workspace;

    fn strict_eq(
        &self,
        left: &u64,
        right: &u64,
        workspace: &mut Self::Workspace,
    ) -> Result<bool, Self::Error> {
        assert!(!workspace.armed, "strict equality ran during commit");
        workspace.strict_eq_calls += 1;
        Ok(left == right)
    }

    fn compare(
        &self,
        left: &u64,
        right: &u64,
        workspace: &mut Self::Workspace,
    ) -> Result<Ordering, Self::Error> {
        assert!(!workspace.armed, "HAMT comparison ran during commit");
        let call = workspace.compare_calls;
        workspace.compare_calls += 1;
        if workspace.fail_compare_at == Some(call) {
            return Err("armed bulk comparison failure");
        }
        Ok(if self.comparator_equal {
            Ordering::Equal
        } else {
            left.cmp(right)
        })
    }
}

impl BulkKeySemantics<u64> for BulkU64Semantics {
    fn strict_total_compare(
        &self,
        left: &u64,
        right: &u64,
        workspace: &mut Self::Workspace,
    ) -> Result<Ordering, Self::Error> {
        assert!(!workspace.armed, "strict total order ran during commit");
        workspace.strict_total_calls += 1;
        Ok(left.cmp(right))
    }
}

#[derive(Debug)]
struct TrackedOwner {
    identity: u64,
    semantic: u64,
    drops: Arc<AtomicUsize>,
}

impl Drop for TrackedOwner {
    fn drop(&mut self) {
        self.drops.fetch_add(1, AtomicOrdering::SeqCst);
    }
}

struct TrackedSemantics;

impl KeySemantics<TrackedOwner> for TrackedSemantics {
    type Error = Infallible;
    type Workspace = ();

    fn strict_eq(
        &self,
        left: &TrackedOwner,
        right: &TrackedOwner,
        _workspace: &mut Self::Workspace,
    ) -> Result<bool, Self::Error> {
        Ok(left.semantic == right.semantic)
    }

    fn compare(
        &self,
        left: &TrackedOwner,
        right: &TrackedOwner,
        _workspace: &mut Self::Workspace,
    ) -> Result<Ordering, Self::Error> {
        Ok(left.semantic.cmp(&right.semantic))
    }
}

struct TrackedValueIdentity;

impl ValueIdentity<TrackedOwner> for TrackedValueIdentity {
    fn identical(&self, left: &TrackedOwner, right: &TrackedOwner) -> bool {
        left.identity == right.identity
    }
}

fn tracked(identity: u64, semantic: u64, drops: &Arc<AtomicUsize>) -> TrackedOwner {
    TrackedOwner {
        identity,
        semantic,
        drops: drops.clone(),
    }
}

fn tracked_entry_arc_counts(
    map: &OtpHamtMap<TrackedOwner, TrackedOwner>,
) -> Vec<(*const Entry<TrackedOwner, TrackedOwner>, usize)> {
    fn visit(
        child: &Child<TrackedOwner, TrackedOwner>,
        counts: &mut Vec<(*const Entry<TrackedOwner, TrackedOwner>, usize)>,
    ) {
        match child {
            Child::Entry(entry) => {
                counts.push((Arc::as_ptr(entry), Arc::strong_count(entry)));
            }
            Child::Node(node) => {
                for child in &node.children {
                    visit(child, counts);
                }
            }
            Child::Collision(collision) => {
                for entry in &collision.entries {
                    counts.push((Arc::as_ptr(entry), Arc::strong_count(entry)));
                }
            }
        }
    }

    let mut counts = Vec::new();
    match map.root.as_deref() {
        None => {}
        Some(HeadNode::Bitmap(head)) => {
            for child in &head.children {
                visit(child, &mut counts);
            }
        }
        Some(HeadNode::Array16(children)) => {
            for child in children {
                visit(child, &mut counts);
            }
        }
    }
    counts
}

impl ValueIdentity<u64> for U64ValueIdentity {
    fn identical(&self, stored: &u64, incoming: &u64) -> bool {
        stored == incoming
    }
}

fn insert_u64(
    map: &OtpHamtMap<u64, u64>,
    route: MapKeyHash64,
    key: u64,
    value: u64,
    policy: InsertPolicy,
) -> Result<OtpHamtMutation<u64, u64>, OtpHamtInsertError<u64, u64, Infallible>> {
    map.insert(
        route,
        key,
        value,
        policy,
        &U64Semantics,
        &mut (),
        &U64ValueIdentity,
    )
}

fn bulk_rows(rows: &[(u64, u64)]) -> Vec<PreplannedRow<u64, u64>> {
    rows.iter()
        .map(|(route, key)| PreplannedRow::new(hash(*route), *key, *key + 100))
        .collect()
}

fn sequential_rows(rows: &[(u64, u64)]) -> OtpHamtMap<u64, u64> {
    let mut map = OtpHamtMap::new();
    for (route, key) in rows {
        map = insert_u64(&map, hash(*route), *key, *key + 100, InsertPolicy::Put)
            .unwrap()
            .map;
    }
    map
}

#[test]
fn full_hash_collisions_keep_the_final_route_in_bulk_and_point_maps() {
    for rows in [
        vec![(7, 1), (7, 2)],
        vec![(7, 1), (7, 2), (8, 3)],
        vec![(7, 1), (8, 3), (7, 2)],
    ] {
        let bulk = bulk_ok(OtpHamtMap::build_preplanned(
            bulk_rows(&rows),
            &BulkU64Semantics {
                comparator_equal: false,
            },
            &mut BulkU64Workspace::default(),
        ));
        let point = sequential_rows(&rows);
        assert_eq!(physical_trace(&bulk), physical_trace(&point));
        assert_eq!(
            physical_trace(&bulk)
                .iter()
                .filter(|event| matches!(event, PhysicalTrace::BitmapStart(_)))
                .count(),
            LEVELS - 1,
        );
        let removed = point
            .remove(hash(7), &2, &U64Semantics, &mut ())
            .unwrap()
            .map;
        let remaining = rows
            .iter()
            .copied()
            .filter(|(_, key)| *key != 2)
            .collect::<Vec<_>>();
        assert_eq!(
            physical_trace(&removed),
            physical_trace(&sequential_rows(&remaining))
        );
    }
}

fn bulk_ok<K, V, E>(
    result: Result<OtpHamtMap<K, V>, OtpHamtBulkError<K, V, E>>,
) -> OtpHamtMap<K, V> {
    match result {
        Ok(map) => map,
        Err(_) => panic!("bulk build must succeed"),
    }
}

fn bulk_error<K, V, E>(
    result: Result<OtpHamtMap<K, V>, OtpHamtBulkError<K, V, E>>,
) -> OtpHamtBulkError<K, V, E> {
    match result {
        Err(error) => error,
        Ok(_) => panic!("bulk build must fail"),
    }
}

impl KeySemantics<u64> for U64Semantics {
    type Error = core::convert::Infallible;
    type Workspace = ();

    fn strict_eq(
        &self,
        left: &u64,
        right: &u64,
        _workspace: &mut Self::Workspace,
    ) -> Result<bool, Self::Error> {
        Ok(left == right)
    }

    fn compare(
        &self,
        left: &u64,
        right: &u64,
        _workspace: &mut Self::Workspace,
    ) -> Result<Ordering, Self::Error> {
        Ok(left.cmp(right))
    }
}

fn hash(value: u64) -> MapKeyHash64 {
    MapKeyHash64::from_raw(value)
}

fn test_collision_sequence<K, V>(entries: Vec<Arc<Entry<K, V>>>) -> CollisionSequence<K, V> {
    CollisionSequence::from_ordered_entries::<Infallible, _>(
        &entries,
        &mut InsertPrepareControl::default(),
    )
    .expect("test collision sequence is valid")
}

fn test_u64_collision_leaf(
    route: MapKeyHash64,
    start: u64,
    len: usize,
) -> Arc<CollisionSequenceNode<u64, u64>> {
    Arc::new(CollisionSequenceNode::Leaf {
        entries: (0..len)
            .map(|offset| {
                let key = start + offset as u64;
                Arc::new(Entry {
                    hash: route,
                    key,
                    value: key + 100,
                })
            })
            .collect::<Vec<_>>()
            .into_boxed_slice(),
    })
}

fn test_collision_branch(
    len: usize,
    height: usize,
    children: Vec<Arc<CollisionSequenceNode<u64, u64>>>,
) -> Arc<CollisionSequenceNode<u64, u64>> {
    Arc::new(CollisionSequenceNode::Branch {
        len,
        height,
        children: children.into_boxed_slice(),
    })
}

fn test_collision_map(
    route: MapKeyHash64,
    sequence: CollisionSequence<u64, u64>,
) -> OtpHamtMap<u64, u64> {
    let len = sequence.len;
    OtpHamtMap {
        root: Some(Arc::new(HeadNode::Bitmap(BitmapNode {
            bitmap: 1 << route_index(route, 0),
            children: vec![Child::Collision(Arc::new(CollisionNode {
                hash: route,
                entries: sequence,
            }))]
            .into_boxed_slice(),
        }))),
        len,
    }
}

fn test_u64_collision_sequence(route: MapKeyHash64, len: usize) -> CollisionSequence<u64, u64> {
    test_collision_sequence(
        (0..len)
            .map(|key| {
                Arc::new(Entry {
                    hash: route,
                    key: key as u64,
                    value: key as u64 + 100,
                })
            })
            .collect(),
    )
}

fn test_u64_two_level_collision_sequence(
    route: MapKeyHash64,
    branch_occupancies: &[usize],
) -> CollisionSequence<u64, u64> {
    let mut next_key = 0_u64;
    let children = branch_occupancies
        .iter()
        .map(|occupancy| {
            let leaves = (0..*occupancy)
                .map(|_| {
                    let leaf = test_u64_collision_leaf(route, next_key, 8);
                    next_key += 8;
                    leaf
                })
                .collect::<Vec<_>>();
            test_collision_branch(occupancy * 8, 1, leaves)
        })
        .collect::<Vec<_>>();
    CollisionSequence {
        len: next_key as usize,
        root: test_collision_branch(next_key as usize, 2, children),
    }
}

#[test]
fn topology_rewrite_memo_visits_shared_version_entries_once() {
    let mut current = sequential_rows(
        &(0_u64..128)
            .map(|key| (key.wrapping_mul(0x9e37_79b9), key))
            .collect::<Vec<_>>(),
    );
    let mut versions = vec![current.clone()];
    for generation in 0_u64..96 {
        let key = generation % 128;
        current = insert_u64(
            &current,
            hash(key.wrapping_mul(0x9e37_79b9)),
            key,
            10_000 + generation,
            InsertPolicy::Put,
        )
        .unwrap()
        .map;
        versions.push(current.clone());
    }

    let unique_source_allocations = versions
        .iter()
        .flat_map(OtpHamtMap::physical_events)
        .filter_map(|event| event.allocation_identity())
        .collect::<HashSet<_>>();
    let unique_count = |kind| {
        unique_source_allocations
            .iter()
            .filter(|identity| identity.kind == kind)
            .count()
    };
    let unique_source_entries = unique_count(3);
    let mut transforms = 0_usize;
    let mut memo = OtpHamtTopologyRewriteMemo::default();
    let rewritten = versions
        .iter()
        .map(|map| {
            map.rewrite_shared_topology(&mut memo, &mut |key, value| {
                transforms += 1;
                Ok::<_, Infallible>((*key, value + 1))
            })
            .unwrap()
        })
        .collect::<Vec<_>>();

    assert_eq!(transforms, unique_source_entries);
    assert_eq!(memo.heads.len(), unique_count(0));
    assert_eq!(memo.bitmaps.len(), unique_count(1));
    assert_eq!(memo.collisions.len(), unique_count(2));
    assert_eq!(memo.entries.len(), unique_source_entries);
    for (source, destination) in versions.iter().zip(&rewritten) {
        assert_eq!(source.len(), destination.len());
        for entry in source.iter() {
            let lookup = destination
                .get(entry.hash(), entry.key(), &U64Semantics, &mut ())
                .unwrap()
                .entry
                .unwrap();
            assert_eq!(*lookup.value(), entry.value() + 1);
        }
    }
}

#[test]
fn topology_rewrite_memo_preserves_shared_collision_sequence_nodes() {
    let route = hash(7);
    let source = sequential_rows(&(0_u64..257).map(|key| (7, key)).collect::<Vec<_>>());
    let changed = insert_u64(&source, route, 128, 90_128, InsertPolicy::Put)
        .unwrap()
        .map;

    let identities = |map: &OtpHamtMap<u64, u64>, kind| {
        map.physical_events()
            .filter_map(|event| event.allocation_identity())
            .filter(|identity| identity.kind == kind)
            .collect::<HashSet<_>>()
    };
    let source_leaves = identities(&source, 4);
    let changed_leaves = identities(&changed, 4);
    let source_branches = identities(&source, 5);
    let changed_branches = identities(&changed, 5);
    assert!(!source_leaves.is_empty());
    assert!(!source_branches.is_empty());
    let shared_leaves = source_leaves.intersection(&changed_leaves).count();
    let shared_branches = source_branches.intersection(&changed_branches).count();
    assert!(shared_leaves > 0);
    assert!(shared_branches > 0);

    let unique_leaves = source_leaves.union(&changed_leaves).count();
    let unique_branches = source_branches.union(&changed_branches).count();
    let unique_entries = [&source, &changed]
        .into_iter()
        .flat_map(|map| map.physical_events())
        .filter_map(|event| event.allocation_identity())
        .filter(|identity| identity.kind == 3)
        .collect::<HashSet<_>>()
        .len();
    let mut transforms = 0_usize;
    let mut memo = OtpHamtTopologyRewriteMemo::default();
    let rewritten_source = source
        .rewrite_shared_topology(&mut memo, &mut |key, value| {
            transforms += 1;
            Ok::<_, Infallible>((*key, value + 1))
        })
        .unwrap();
    let rewritten_changed = changed
        .rewrite_shared_topology(&mut memo, &mut |key, value| {
            transforms += 1;
            Ok::<_, Infallible>((*key, value + 1))
        })
        .unwrap();

    assert_eq!(transforms, unique_entries);
    assert_eq!(memo.collision_leaves.len(), unique_leaves);
    assert_eq!(memo.collision_branches.len(), unique_branches);
    let rewritten_source_leaves = identities(&rewritten_source, 4);
    let rewritten_changed_leaves = identities(&rewritten_changed, 4);
    let rewritten_source_branches = identities(&rewritten_source, 5);
    let rewritten_changed_branches = identities(&rewritten_changed, 5);
    assert_eq!(
        rewritten_source_leaves
            .intersection(&rewritten_changed_leaves)
            .count(),
        shared_leaves
    );
    assert_eq!(
        rewritten_source_branches
            .intersection(&rewritten_changed_branches)
            .count(),
        shared_branches
    );
    assert_eq!(
        *rewritten_source
            .get(route, &128, &U64Semantics, &mut ())
            .unwrap()
            .entry
            .unwrap()
            .value(),
        229
    );
    assert_eq!(
        *rewritten_changed
            .get(route, &128, &U64Semantics, &mut ())
            .unwrap()
            .entry
            .unwrap()
            .value(),
        90_129
    );
}

#[test]
fn borrowed_candidates_keep_original_edges_for_collision_and_bitmap_routes() {
    let source = sequential_rows(&[(0x0001, 1), (0x0011, 17), (0x0011, 18)]);
    let root = source.root.as_ref().unwrap();
    let owners = Arc::strong_count(root);

    let collision = source.borrowed_candidates(hash(0x0011)).unwrap();
    assert_eq!(Arc::strong_count(root), owners);
    assert_eq!(collision.len(), 2);
    for (index, key) in [17, 18].into_iter().enumerate() {
        let borrowed = collision.get(index).unwrap();
        let found = source
            .get(hash(0x0011), &key, &U64Semantics, &mut ())
            .unwrap();
        assert!(core::ptr::eq(borrowed, found.entry.unwrap().as_ref()));
        assert_eq!(*borrowed.value(), key + 100);
    }
    assert!(collision.get(2).is_none());

    let singleton = source.borrowed_candidates(hash(0x0001)).unwrap();
    assert_eq!(singleton.len(), 1);
    assert_eq!(*singleton.get(0).unwrap().key(), 1);
    assert!(singleton.get(1).is_none());
    let absent = source.borrowed_candidates(hash(0x0021)).unwrap();
    assert_eq!(absent.len(), 0);
    assert!(absent.get(0).is_none());
    assert_eq!(Arc::strong_count(root), owners);
}

#[test]
fn selected_query_retries_path_allocation_without_semantic_replay() {
    let source = sequential_rows(&[(7, 1), (7, 2), (7, 3)]);
    let route = source.prepare_query_route(hash(7)).unwrap();
    assert_eq!(route.candidate_count(), 3);
    assert_eq!(route.report().route_depth, LEVELS);
    assert_eq!(*route.candidate(1).unwrap().unwrap().key(), 2);

    let selected = route.select(1).unwrap();
    assert_eq!(
        (*selected.key().unwrap(), *selected.value().unwrap()),
        (2, 102)
    );
    let error = match selected.try_prepare_remove_with_reserve_fault(0) {
        Ok(_) => panic!("the selected path-copy reservation must reject"),
        Err(error) => error,
    };
    let (cause, selected) = error.into_parts();
    assert!(matches!(cause, OtpHamtError::Storage(_)));
    assert_eq!(
        (*selected.key().unwrap(), *selected.value().unwrap()),
        (2, 102)
    );

    let prepared = match selected.try_prepare_remove() {
        Ok(prepared) => prepared,
        Err(_) => panic!("the selected path-copy retry must succeed"),
    };
    let removed = prepared.commit();
    assert_eq!(source.len(), 3);
    assert_eq!(removed.map.len(), 2);
    let removed_entry = removed.removed;
    assert_eq!((*removed_entry.key(), *removed_entry.value()), (2, 102));
    assert!(
        removed
            .map
            .get(hash(7), &2, &U64Semantics, &mut ())
            .unwrap()
            .entry
            .is_none()
    );
}

#[test]
fn selected_query_removes_through_internal_bitmap_route() {
    let source = sequential_rows(&[(0x0001, 1), (0x0011, 17), (0x0002, 2)]);
    let route = source.prepare_query_route(hash(0x0011)).unwrap();
    assert_eq!(route.candidate_count(), 1);
    assert_eq!(route.report().route_depth, 2);
    assert_eq!(*route.candidate(0).unwrap().unwrap().key(), 17);

    let selected = route.select(0).unwrap();
    let prepared = match selected.try_prepare_remove() {
        Ok(prepared) => prepared,
        Err(_) => panic!("the internal-bitmap removal must prepare"),
    };
    let removed = prepared.commit();

    assert_eq!(source.len(), 3);
    assert_eq!(removed.map.len(), 2);
    assert_eq!(*removed.removed.key(), 17);
    assert!(
        removed
            .map
            .get(hash(0x0011), &17, &U64Semantics, &mut ())
            .unwrap()
            .entry
            .is_none()
    );
    for (route, key) in [(0x0001, 1), (0x0002, 2)] {
        let survivor = removed
            .map
            .get(hash(route), &key, &U64Semantics, &mut ())
            .unwrap()
            .entry
            .unwrap();
        assert_eq!((*survivor.key(), *survivor.value()), (key, key + 100));
    }
}

#[test]
fn selected_query_removes_from_large_collision_by_fixed_depth_path_copy() {
    const ENTRIES: usize = 4096;
    let route_hash = hash(7);
    let mut collision_entries = Vec::with_capacity(ENTRIES);
    for key in 0..ENTRIES {
        collision_entries.push(Arc::new(Entry {
            hash: route_hash,
            key,
            value: key + 10_000,
        }));
    }
    let collision = Arc::new(CollisionNode {
        hash: route_hash,
        entries: test_collision_sequence(collision_entries),
    });
    let route_index = route_index(route_hash, 0);
    let source = OtpHamtMap {
        root: Some(Arc::new(HeadNode::Bitmap(BitmapNode {
            bitmap: 1_u16 << route_index,
            children: vec![Child::Collision(collision)].into_boxed_slice(),
        }))),
        len: ENTRIES,
    };

    let route = source.prepare_query_route(route_hash).unwrap();
    assert_eq!(route.candidate_count(), ENTRIES);
    assert_eq!(
        *route.candidate(ENTRIES - 1).unwrap().unwrap().key(),
        ENTRIES - 1
    );
    let selected = route.select(ENTRIES - 1).unwrap();
    let prepared = match selected.try_prepare_remove() {
        Ok(prepared) => prepared,
        Err(_) => panic!("large collision removal preparation must succeed"),
    };
    let removed = prepared.commit();
    assert_eq!(removed.map.len(), ENTRIES - 1);
    assert_eq!(*removed.removed.key(), ENTRIES - 1);
}

#[test]
fn selected_query_replaces_large_collision_without_semantic_replay() {
    const ENTRIES: usize = 4096;
    let route_hash = hash(7);
    let mut collision_entries = Vec::with_capacity(ENTRIES);
    for key in 0..ENTRIES {
        let key = key as u64;
        collision_entries.push(Arc::new(Entry {
            hash: route_hash,
            key,
            value: key + 10_000,
        }));
    }
    let collision = Arc::new(CollisionNode {
        hash: route_hash,
        entries: test_collision_sequence(collision_entries),
    });
    let route_index = route_index(route_hash, 0);
    let source = OtpHamtMap {
        root: Some(Arc::new(HeadNode::Bitmap(BitmapNode {
            bitmap: 1_u16 << route_index,
            children: vec![Child::Collision(collision)].into_boxed_slice(),
        }))),
        len: ENTRIES,
    };

    let selected = source
        .prepare_query_route(route_hash)
        .unwrap()
        .select(ENTRIES - 1)
        .unwrap();
    let error =
        match selected.try_prepare_replace_with_reserve_fault((ENTRIES - 1) as u64, 99_999, 0) {
            Ok(_) => panic!("selected replacement reserve must fail"),
            Err(error) => error,
        };
    let (cause, selected, key, value) = error.into_parts();
    assert!(matches!(cause, OtpHamtError::Storage(_)));
    assert_eq!((key, value), ((ENTRIES - 1) as u64, 99_999));

    let prepared = match selected.try_prepare_replace(key, value) {
        Ok(prepared) => prepared,
        Err(_) => panic!("selected replacement retry must succeed"),
    };
    let replaced = prepared.commit();
    assert_eq!(source.len(), ENTRIES);
    assert_eq!(replaced.map.len(), ENTRIES);
    assert!(!replaced.inserted);
    assert_eq!(
        *replaced.previous.unwrap().value(),
        (ENTRIES - 1) as u64 + 10_000
    );
    assert_eq!(
        *replaced
            .map
            .get(route_hash, &((ENTRIES - 1) as u64), &U64Semantics, &mut ())
            .unwrap()
            .entry
            .unwrap()
            .value(),
        99_999
    );
    assert_eq!(
        *source
            .get(route_hash, &((ENTRIES - 1) as u64), &U64Semantics, &mut ())
            .unwrap()
            .entry
            .unwrap()
            .value(),
        (ENTRIES - 1) as u64 + 10_000
    );
}

#[test]
fn proven_collision_order_inserts_by_fixed_depth_path_copy() {
    const ENTRIES: usize = 4096;
    const INSERTION: usize = ENTRIES / 2;
    let route_hash = hash(11);
    let mut collision_entries = Vec::with_capacity(ENTRIES);
    for ordinal in 0..ENTRIES {
        let key = (ordinal as u64) * 2;
        collision_entries.push(Arc::new(Entry {
            hash: route_hash,
            key,
            value: key + 10_000,
        }));
    }
    let collision = Arc::new(CollisionNode {
        hash: route_hash,
        entries: test_collision_sequence(collision_entries),
    });
    let route_index = route_index(route_hash, 0);
    let source = OtpHamtMap {
        root: Some(Arc::new(HeadNode::Bitmap(BitmapNode {
            bitmap: 1_u16 << route_index,
            children: vec![Child::Collision(collision)].into_boxed_slice(),
        }))),
        len: ENTRIES,
    };
    let incoming_key = (INSERTION as u64) * 2 - 1;

    let route = source.prepare_query_route(route_hash).unwrap();
    assert_eq!(route.candidate_count(), ENTRIES);
    let error = match route.try_prepare_missing_insert_with_reserve_fault(
        incoming_key,
        88_888,
        INSERTION,
        0,
    ) {
        Ok(_) => panic!("missing insertion reserve must fail"),
        Err(error) => error,
    };
    let (cause, route, key, value, insertion) = error.into_parts();
    assert!(matches!(cause, OtpHamtError::Storage(_)));
    assert_eq!((key, value, insertion), (incoming_key, 88_888, INSERTION));

    let prepared = match route.try_prepare_missing_insert(key, value, insertion) {
        Ok(prepared) => prepared,
        Err(_) => panic!("missing insertion retry must succeed"),
    };
    let inserted = prepared.commit();
    assert_eq!(source.len(), ENTRIES);
    assert_eq!(inserted.map.len(), ENTRIES + 1);
    assert!(inserted.inserted);
    assert!(inserted.previous.is_none());
    let inserted_route = inserted.map.prepare_query_route(route_hash).unwrap();
    assert_eq!(inserted_route.candidate_count(), ENTRIES + 1);
    assert_eq!(
        *inserted_route.candidate(INSERTION).unwrap().unwrap().key(),
        incoming_key
    );
    assert_eq!(
        *inserted_route
            .candidate(INSERTION + 1)
            .unwrap()
            .unwrap()
            .key(),
        (INSERTION as u64) * 2
    );
    assert_eq!(
        source
            .prepare_query_route(route_hash)
            .unwrap()
            .candidate_count(),
        ENTRIES
    );
}

#[test]
fn selected_first_collision_route_reserve_retries_from_original_map() {
    let source = sequential_rows(&[(7, 1)]);
    let original = physical_trace(&source);
    let route = source.prepare_query_route(hash(7)).unwrap();
    let error = match route.try_prepare_missing_insert_with_reserve_fault(2, 102, 1, 3) {
        Err(error) => error,
        Ok(_) => panic!("first collision route reservation must reject"),
    };
    let (cause, route, key, value, insertion) = error.into_parts();
    assert!(
        matches!(
            &cause,
            OtpHamtError::Storage("point-insert collision route")
        ),
        "selected first collision reserve ordinal 3 returned {cause:?}"
    );
    assert_eq!(physical_trace(&source), original);
    let prepared = match route.try_prepare_missing_insert(key, value, insertion) {
        Ok(prepared) => prepared,
        Err(_) => panic!("selected first collision retry must succeed"),
    };
    let result = prepared.commit();
    assert_eq!(
        physical_trace(&result.map),
        physical_trace(&sequential_rows(&[(7, 1), (7, 2)]))
    );
}

#[test]
fn proven_missing_insert_matches_generic_point_topology() {
    fn selected_insert(
        source: &OtpHamtMap<u64, u64>,
        route_hash: MapKeyHash64,
        key: u64,
        value: u64,
        insertion: usize,
    ) -> OtpHamtMap<u64, u64> {
        let route = source.prepare_query_route(route_hash).unwrap();
        let prepared = match route.try_prepare_missing_insert(key, value, insertion) {
            Ok(prepared) => prepared,
            Err(_) => panic!("proven missing insert must prepare"),
        };
        prepared.commit().map
    }

    let fixtures = [
        (OtpHamtMap::new(), 7, 10, 0),
        (sequential_rows(&[(7, 10)]), 7, 5, 0),
        (sequential_rows(&[(7, 10)]), 7, 15, 1),
        (sequential_rows(&[(7, 10), (7, 20), (7, 30)]), 7, 5, 0),
        (sequential_rows(&[(7, 10), (7, 20), (7, 30)]), 7, 25, 2),
        (sequential_rows(&[(7, 10), (7, 20), (7, 30)]), 7, 35, 3),
        (sequential_rows(&[(0x0001, 1), (0x0011, 17)]), 0x0021, 33, 0),
        (sequential_rows(&[(0x0001, 1)]), 0x1001, 4097, 0),
    ];
    for (source, route, key, insertion) in fixtures {
        let route_hash = hash(route);
        let selected = selected_insert(&source, route_hash, key, key + 100, insertion);
        let generic = insert_u64(&source, route_hash, key, key + 100, InsertPolicy::Put)
            .unwrap()
            .map;
        assert_eq!(physical_trace(&selected), physical_trace(&generic));
        assert_eq!(
            *selected
                .get(route_hash, &key, &U64Semantics, &mut ())
                .unwrap()
                .entry
                .unwrap()
                .value(),
            key + 100
        );
    }
}

#[test]
fn selected_and_generic_collision_mutations_share_every_boundary_topology() {
    let route = hash(7);
    for width in [16, 256] {
        let source = test_collision_map(route, test_u64_collision_sequence(route, width));
        let selected = source
            .prepare_query_route(route)
            .unwrap()
            .try_prepare_missing_insert(width as u64, width as u64 + 100, width)
            .unwrap_or_else(|_| panic!("selected collision insertion must prepare"))
            .commit()
            .map;
        let generic = insert_u64(
            &source,
            route,
            width as u64,
            width as u64 + 100,
            InsertPolicy::Put,
        )
        .unwrap()
        .map;
        assert_eq!(physical_trace(&selected), physical_trace(&generic));
    }

    let removal_cases = [
        (test_u64_collision_sequence(route, 17), 9),
        (
            CollisionSequence {
                len: 17,
                root: test_collision_branch(
                    17,
                    1,
                    vec![
                        test_u64_collision_leaf(route, 0, 8),
                        test_u64_collision_leaf(route, 8, 9),
                    ],
                ),
            },
            0,
        ),
        (test_u64_two_level_collision_sequence(route, &[8, 9]), 0),
        (test_u64_two_level_collision_sequence(route, &[9, 8]), 9 * 8),
        (test_u64_two_level_collision_sequence(route, &[8, 8]), 0),
    ];
    for (sequence, index) in removal_cases {
        let key = sequence.get(index).unwrap().key;
        let source = test_collision_map(route, sequence);
        let selected = source
            .prepare_query_route(route)
            .unwrap()
            .select(index)
            .unwrap()
            .try_prepare_remove()
            .unwrap_or_else(|_| panic!("selected collision removal must prepare"))
            .commit()
            .map;
        let generic = source
            .remove(route, &key, &U64Semantics, &mut ())
            .unwrap()
            .map;
        assert_eq!(physical_trace(&selected), physical_trace(&generic));
        assert_eq!(
            selected.iter().map(|entry| entry.key).collect::<Vec<_>>(),
            generic.iter().map(|entry| entry.key).collect::<Vec<_>>()
        );
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PhysicalTrace {
    Empty,
    HeadBitmapStart(u16),
    HeadArray16Start,
    BitmapStart(u16),
    CollisionStart(u64, usize),
    CollisionSequenceLeafStart(usize),
    CollisionSequenceBranchStart(usize),
    Entry(u64, u64, u64),
    HeadEnd,
    BitmapEnd,
    CollisionEnd,
    CollisionSequenceEnd,
}

fn physical_trace(map: &OtpHamtMap<u64, u64>) -> Vec<PhysicalTrace> {
    map.physical_events()
        .map(|event| match event {
            OtpHamtPhysicalEvent::Empty => PhysicalTrace::Empty,
            OtpHamtPhysicalEvent::HeadBitmapStart { bitmap, .. } => {
                PhysicalTrace::HeadBitmapStart(bitmap)
            }
            OtpHamtPhysicalEvent::HeadArray16Start { .. } => PhysicalTrace::HeadArray16Start,
            OtpHamtPhysicalEvent::BitmapStart { bitmap, .. } => PhysicalTrace::BitmapStart(bitmap),
            OtpHamtPhysicalEvent::CollisionStart { hash, len, .. } => {
                PhysicalTrace::CollisionStart(hash.get(), len)
            }
            OtpHamtPhysicalEvent::CollisionSequenceLeafStart { entry_count, .. } => {
                PhysicalTrace::CollisionSequenceLeafStart(entry_count)
            }
            OtpHamtPhysicalEvent::CollisionSequenceBranchStart { child_count, .. } => {
                PhysicalTrace::CollisionSequenceBranchStart(child_count)
            }
            OtpHamtPhysicalEvent::Entry(entry) => {
                PhysicalTrace::Entry(entry.hash().get(), *entry.key(), *entry.value())
            }
            OtpHamtPhysicalEvent::HeadEnd => PhysicalTrace::HeadEnd,
            OtpHamtPhysicalEvent::BitmapEnd => PhysicalTrace::BitmapEnd,
            OtpHamtPhysicalEvent::CollisionEnd => PhysicalTrace::CollisionEnd,
            OtpHamtPhysicalEvent::CollisionSequenceEnd => PhysicalTrace::CollisionSequenceEnd,
        })
        .collect()
}

fn tracked_physical_trace(map: &OtpHamtMap<TrackedOwner, TrackedOwner>) -> Vec<PhysicalTrace> {
    map.physical_events()
        .map(|event| match event {
            OtpHamtPhysicalEvent::Empty => PhysicalTrace::Empty,
            OtpHamtPhysicalEvent::HeadBitmapStart { bitmap, .. } => {
                PhysicalTrace::HeadBitmapStart(bitmap)
            }
            OtpHamtPhysicalEvent::HeadArray16Start { .. } => PhysicalTrace::HeadArray16Start,
            OtpHamtPhysicalEvent::BitmapStart { bitmap, .. } => PhysicalTrace::BitmapStart(bitmap),
            OtpHamtPhysicalEvent::CollisionStart { hash, len, .. } => {
                PhysicalTrace::CollisionStart(hash.get(), len)
            }
            OtpHamtPhysicalEvent::CollisionSequenceLeafStart { entry_count, .. } => {
                PhysicalTrace::CollisionSequenceLeafStart(entry_count)
            }
            OtpHamtPhysicalEvent::CollisionSequenceBranchStart { child_count, .. } => {
                PhysicalTrace::CollisionSequenceBranchStart(child_count)
            }
            OtpHamtPhysicalEvent::Entry(entry) => PhysicalTrace::Entry(
                entry.hash().get(),
                entry.key().identity,
                entry.value().identity,
            ),
            OtpHamtPhysicalEvent::HeadEnd => PhysicalTrace::HeadEnd,
            OtpHamtPhysicalEvent::BitmapEnd => PhysicalTrace::BitmapEnd,
            OtpHamtPhysicalEvent::CollisionEnd => PhysicalTrace::CollisionEnd,
            OtpHamtPhysicalEvent::CollisionSequenceEnd => PhysicalTrace::CollisionSequenceEnd,
        })
        .collect()
}

#[test]
fn kernel_layout_and_inline_iterator_capacity_are_exact() {
    assert_eq!(size_of::<Entry<u64, u64>>(), 24);
    assert_eq!(size_of::<Child<u64, u64>>(), 16);
    assert_eq!(size_of::<HeadNode<u64, u64>>(), 24);
    assert_eq!(size_of::<OtpHamtMap<u64, u64>>(), 16);
    assert_eq!(size_of::<BitmapNode<u64, u64>>(), 24);
    assert_eq!(size_of::<CollisionNode<u64, u64>>(), 24);
    assert_eq!(size_of::<OtpHamtPhysicalEvent<'static, u64, u64>>(), 48);
    assert_eq!(size_of::<OtpHamtPhysicalEvents<'static, u64, u64>>(), 2_448);
    assert_eq!(size_of::<PreparedLayer<u64, u64>>(), 40);
    assert_eq!(size_of::<PreparedPath<u64, u64>>(), 648);
    assert_eq!(size_of::<PreparedSplitLayer<u64, u64>>(), 32);
    assert_eq!(size_of::<PreparedSplit<u64, u64>>(), 520);
    assert_eq!(size_of::<PreparedLeaf<u64, u64>>(), 536);
    assert_eq!(size_of::<OtpHamtPointReport>(), 8);
    assert_eq!(align_of::<OtpHamtPointReport>(), 8);
    assert_eq!(size_of::<OtpHamtLookup<u64, u64>>(), 16);
    assert_eq!(align_of::<OtpHamtLookup<u64, u64>>(), 8);
    assert_eq!(size_of::<OtpHamtMutation<u64, u64>>(), 64);
    assert_eq!(align_of::<OtpHamtMutation<u64, u64>>(), 8);
    assert_eq!(size_of::<OtpHamtRemoval<u64, u64>>(), 32);
    assert_eq!(align_of::<OtpHamtRemoval<u64, u64>>(), 8);
    assert_eq!(size_of::<PreparedPointInsert<u64, u64>>(), 1_224);
    assert_eq!(size_of::<RemoveLayerPlan<'static, u64, u64>>(), 40);
    assert_eq!(size_of::<PointRemovePlan<'static, u64, u64>>(), 696);
    assert_eq!(size_of::<PreparedRemoveLeaf<u64, u64>>(), 32);
    assert_eq!(size_of::<PreparedRemoveLayer<u64, u64>>(), 40);
    assert_eq!(size_of::<PreparedRemovePath<u64, u64>>(), 648);
    assert_eq!(size_of::<PreparedPointRemove<u64, u64>>(), 704);
    assert_eq!(size_of::<BulkChildSources>(), 264);
    assert_eq!(size_of::<BulkPlanNode<u64, u64>>(), 296);
    assert_eq!(size_of::<PreparedBulkBuild<u64, u64>>(), 112);
    assert_eq!(ITER_STACK_CAPACITY, 17);
}

fn deepest_collision_map() -> OtpHamtMap<u64, u64> {
    fn singleton_node(child: Child<u64, u64>) -> Child<u64, u64> {
        Child::Node(Arc::new(BitmapNode {
            bitmap: 1,
            children: vec![child].into_boxed_slice(),
        }))
    }

    let first = Arc::new(Entry {
        hash: hash(0),
        key: 1,
        value: 101,
    });
    let second = Arc::new(Entry {
        hash: hash(0),
        key: 2,
        value: 102,
    });
    let mut child = Child::Collision(Arc::new(CollisionNode {
        hash: hash(0),
        entries: test_collision_sequence(vec![first, second]),
    }));
    for _ in 1..LEVELS {
        child = singleton_node(child);
    }
    OtpHamtMap {
        root: Some(Arc::new(HeadNode::Bitmap(BitmapNode {
            bitmap: 1,
            children: vec![child].into_boxed_slice(),
        }))),
        len: 2,
    }
}

#[test]
fn point_reports_pin_empty_head_collision_and_maximum_routes() {
    let empty = OtpHamtMap::<u64, u64>::new();
    let lookup = empty.get(hash(0), &1, &U64Semantics, &mut ()).unwrap();
    assert!(lookup.entry.is_none());
    assert_eq!(lookup.report.route_depth, 0);
    let removal = empty.remove(hash(0), &1, &U64Semantics, &mut ()).unwrap();
    assert!(removal.removed.is_none());
    assert_eq!(removal.report.route_depth, 0);
    let inserted = insert_u64(&empty, hash(1), 1, 101, InsertPolicy::Put).unwrap();
    assert_eq!(inserted.report.route_depth, 0);

    let head = inserted.map;
    let lookup = head.get(hash(1), &1, &U64Semantics, &mut ()).unwrap();
    assert!(lookup.entry.is_some());
    assert_eq!(lookup.report.route_depth, 1);
    let unchanged = insert_u64(&head, hash(1), 1, 101, InsertPolicy::Put).unwrap();
    assert_eq!(unchanged.report.route_depth, 1);
    assert!(Arc::ptr_eq(
        head.root.as_ref().unwrap(),
        unchanged.map.root.as_ref().unwrap()
    ));
    let removal = head.remove(hash(1), &1, &U64Semantics, &mut ()).unwrap();
    assert_eq!(removal.report.route_depth, 1);

    let deep = deepest_collision_map();
    for key in [1, 9] {
        let lookup = deep.get(hash(0), &key, &U64Semantics, &mut ()).unwrap();
        assert_eq!(lookup.entry.is_some(), key == 1);
        assert_eq!(lookup.report.route_depth, LEVELS);
    }
    let unchanged = insert_u64(&deep, hash(0), 2, 102, InsertPolicy::Put).unwrap();
    assert_eq!(unchanged.report.route_depth, LEVELS);
    assert!(Arc::ptr_eq(
        deep.root.as_ref().unwrap(),
        unchanged.map.root.as_ref().unwrap()
    ));
    let inserted = insert_u64(&deep, hash(0), 9, 109, InsertPolicy::Put).unwrap();
    assert!(inserted.inserted);
    assert_eq!(inserted.report.route_depth, LEVELS);
    let missing = deep.remove(hash(0), &9, &U64Semantics, &mut ()).unwrap();
    assert!(missing.removed.is_none());
    assert_eq!(missing.report.route_depth, LEVELS);
    let removed = deep.remove(hash(0), &2, &U64Semantics, &mut ()).unwrap();
    assert!(removed.removed.is_some());
    assert_eq!(removed.report.route_depth, LEVELS);
}

fn cursor_keys(mut cursor: OtpHamtCursor<u64, u64>) -> Vec<u64> {
    let mut keys = Vec::new();
    while let Some(entry) = cursor.current() {
        keys.push(*entry.key());
        cursor.advance().unwrap();
    }
    keys
}

fn resumed_cursor_keys(mut cursor: OtpHamtResumedCursor<u64, u64>) -> Vec<u64> {
    let mut keys = Vec::new();
    while let Some(entry) = cursor.current() {
        keys.push(*entry.key());
        cursor.advance().unwrap();
    }
    keys
}

fn representative_cursor_map(key_offset: u64) -> OtpHamtMap<u64, u64> {
    let mut map = OtpHamtMap::new();
    for route in 0..FANOUT as u64 {
        let key = key_offset + route;
        map = insert_u64(&map, hash(route), key, key + 100, InsertPolicy::Put)
            .unwrap()
            .map;
    }
    let internal_key = key_offset + 100;
    map = insert_u64(
        &map,
        hash(0x10),
        internal_key,
        internal_key + 100,
        InsertPolicy::Put,
    )
    .unwrap()
    .map;
    let collision_key = key_offset + 200;
    insert_u64(
        &map,
        hash(7),
        collision_key,
        collision_key + 100,
        InsertPolicy::Put,
    )
    .unwrap()
    .map
}

#[test]
fn owning_cursor_matches_the_sole_entry_dfs_in_both_directions() {
    let empty = OtpHamtMap::<u64, u64>::new();
    let mut empty_cursor = empty.cursor().unwrap();
    assert!(empty_cursor.current().is_none());
    assert_eq!(empty_cursor.stack_depth(), 0);
    assert_eq!(empty_cursor.heap_reserved_bytes(), 0);
    assert!(!empty_cursor.advance().unwrap());
    assert!(!empty_cursor.advance().unwrap());

    let mut maps = Vec::new();
    maps.push(
        insert_u64(&empty, hash(1), 1, 101, InsertPolicy::Put)
            .unwrap()
            .map,
    );
    let mut collision = OtpHamtMap::new();
    for key in [3, 1, 2] {
        collision = insert_u64(&collision, hash(7), key, key + 100, InsertPolicy::Put)
            .unwrap()
            .map;
    }
    maps.push(collision);
    let mut mixed = OtpHamtMap::new();
    for (route, key) in [
        (0, 100),
        (0, 101),
        (0x10, 102),
        (0x20, 103),
        (1, 104),
        (2, 105),
    ] {
        mixed = insert_u64(&mixed, hash(route), key, key + 100, InsertPolicy::Put)
            .unwrap()
            .map;
    }
    maps.push(mixed);
    let mut array = OtpHamtMap::new();
    for key in 0..FANOUT as u64 {
        array = insert_u64(&array, hash(key), key, key + 100, InsertPolicy::Put)
            .unwrap()
            .map;
    }
    assert!(array.head_is_array());
    maps.push(array);
    maps.push(deepest_collision_map());

    for map in maps {
        let forward = map.iter().map(|entry| *entry.key()).collect::<Vec<_>>();
        let reverse = map.iter_rev().map(|entry| *entry.key()).collect::<Vec<_>>();
        assert_eq!(cursor_keys(map.cursor().unwrap()), forward);
        assert_eq!(cursor_keys(map.cursor_rev().unwrap()), reverse);
        assert_eq!(reverse, forward.into_iter().rev().collect::<Vec<_>>());
    }

    let deep = deepest_collision_map();
    let forward = deep.cursor().unwrap();
    assert_eq!(forward.stack_depth(), ITER_STACK_CAPACITY);
    assert_eq!(forward.current().map(Entry::key), Some(&1));
    let reverse = deep.cursor_rev().unwrap();
    assert_eq!(reverse.stack_depth(), ITER_STACK_CAPACITY);
    assert_eq!(reverse.current().map(Entry::key), Some(&2));
}

#[test]
fn checkpoints_round_trip_every_physical_position_and_compatible_map() {
    let map = representative_cursor_map(1_000);
    let compatible = representative_cursor_map(10_000);
    assert!(map.head_is_array());
    assert!(compatible.head_is_array());

    for reverse in [false, true] {
        let expected = if reverse {
            map.iter_rev().map(|entry| *entry.key()).collect::<Vec<_>>()
        } else {
            map.iter().map(|entry| *entry.key()).collect::<Vec<_>>()
        };
        let compatible_expected = if reverse {
            compatible
                .iter_rev()
                .map(|entry| *entry.key())
                .collect::<Vec<_>>()
        } else {
            compatible
                .iter()
                .map(|entry| *entry.key())
                .collect::<Vec<_>>()
        };
        let mut cursor = if reverse {
            map.cursor_rev().unwrap()
        } else {
            map.cursor().unwrap()
        };
        for position in 0..expected.len() {
            assert_eq!(cursor.current().map(Entry::key), Some(&expected[position]));
            let checkpoint = cursor.checkpoint().unwrap();
            let limbs = checkpoint.to_number_limbs();
            assert_eq!(
                OtpHamtCursorCheckpoint::from_number_limbs(&limbs).unwrap(),
                checkpoint
            );
            let resumed = map.cursor_from_checkpoint(checkpoint).unwrap();
            assert_eq!(resumed.checkpoint(), Some(checkpoint));
            assert_eq!(resumed_cursor_keys(resumed), expected[position..].to_vec());
            let compatible_resumed = compatible.cursor_from_checkpoint(checkpoint).unwrap();
            assert_eq!(
                compatible_resumed.current().map(Entry::key),
                Some(&compatible_expected[position])
            );
            cursor.advance().unwrap();
        }
        assert!(cursor.current().is_none());
        assert!(cursor.checkpoint().is_none());
        assert!(!cursor.advance().unwrap());
    }

    let empty = OtpHamtMap::<u64, u64>::new();
    assert!(empty.cursor().unwrap().checkpoint().is_none());
    assert!(empty.cursor_rev().unwrap().checkpoint().is_none());
}

#[test]
fn checkpoint_codec_is_canonical_and_rejects_malformed_coordinates() {
    let singleton = insert_u64(&OtpHamtMap::new(), hash(0), 1, 101, InsertPolicy::Put)
        .unwrap()
        .map;
    let checkpoint = singleton.cursor().unwrap().checkpoint().unwrap();
    assert_eq!(
        checkpoint.to_number_limbs(),
        [0, 0, 1, 1, CURSOR_CHECKPOINT_VERSION | 4]
    );
    for len in [0, 1, 4, 6] {
        assert!(matches!(
            OtpHamtCursorCheckpoint::from_number_limbs(&[0; 6][..len]),
            Err(OtpHamtResumeError::InvalidCheckpoint(_))
        ));
    }

    let mut malformed = checkpoint;
    malformed.control ^= 1 << 32;
    assert!(matches!(
        malformed.decode(),
        Err(OtpHamtResumeError::InvalidCheckpoint(_))
    ));
    malformed = checkpoint;
    malformed.control |= 1 << 7;
    assert!(matches!(
        malformed.decode(),
        Err(OtpHamtResumeError::InvalidCheckpoint(_))
    ));
    malformed = checkpoint;
    malformed.control &= !CURSOR_CHECKPOINT_DEPTH_MASK;
    assert!(matches!(
        malformed.decode(),
        Err(OtpHamtResumeError::InvalidCheckpoint(_))
    ));
    malformed = checkpoint;
    malformed.control = (malformed.control & !CURSOR_CHECKPOINT_DEPTH_MASK)
        | ((LEVELS as u64 + 1) << CURSOR_CHECKPOINT_DEPTH_SHIFT);
    assert!(matches!(
        malformed.decode(),
        Err(OtpHamtResumeError::InvalidCheckpoint(_))
    ));
    malformed = checkpoint;
    malformed.packed_path = 1 << BITS_PER_LEVEL;
    assert!(matches!(
        malformed.decode(),
        Err(OtpHamtResumeError::InvalidCheckpoint(_))
    ));
    malformed = checkpoint;
    malformed.expected_len = 0;
    assert!(matches!(
        malformed.decode(),
        Err(OtpHamtResumeError::InvalidCheckpoint(_))
    ));
    malformed = checkpoint;
    malformed.visited = 0;
    assert!(matches!(
        malformed.decode(),
        Err(OtpHamtResumeError::InvalidCheckpoint(_))
    ));
    malformed = checkpoint;
    malformed.visited = 2;
    assert!(matches!(
        malformed.decode(),
        Err(OtpHamtResumeError::InvalidCheckpoint(_))
    ));
    malformed = checkpoint;
    malformed.collision_ordinal = 1;
    assert!(matches!(
        malformed.decode(),
        Err(OtpHamtResumeError::InvalidCheckpoint(_))
    ));

    let mut absent = checkpoint;
    absent.packed_path = 15;
    assert!(matches!(
        singleton.cursor_from_checkpoint(absent),
        Err(OtpHamtResumeError::InvalidCheckpoint(_))
    ));
    let mut wrong_kind = checkpoint;
    wrong_kind.control |= CURSOR_CHECKPOINT_COLLISION_BIT;
    assert!(matches!(
        singleton.cursor_from_checkpoint(wrong_kind),
        Err(OtpHamtResumeError::InvalidCheckpoint(_))
    ));
}

#[test]
fn reverse_checkpoints_use_ordinals_from_the_physical_end() {
    let mut collision = OtpHamtMap::new();
    for key in 1..=3 {
        collision = insert_u64(&collision, hash(7), key, key + 100, InsertPolicy::Put)
            .unwrap()
            .map;
    }
    let expected = collision
        .iter_rev()
        .map(|entry| *entry.key())
        .collect::<Vec<_>>();
    let mut cursor = collision.cursor_rev().unwrap();
    for (ordinal, key) in expected.into_iter().enumerate() {
        let checkpoint = cursor.checkpoint().unwrap();
        let decoded = checkpoint.decode().unwrap();
        assert_eq!(decoded.direction, IterDirection::Reverse);
        assert_eq!(decoded.kind, CursorCheckpointKind::Collision);
        assert_eq!(decoded.collision_ordinal, ordinal);
        assert_eq!(cursor.current().map(Entry::key), Some(&key));
        assert_eq!(
            collision
                .cursor_from_checkpoint(checkpoint)
                .unwrap()
                .current()
                .map(Entry::key),
            Some(&key)
        );
        cursor.advance().unwrap();
    }
}

#[test]
fn deepest_collision_checkpoints_fill_the_fixed_physical_route() {
    let map = deepest_collision_map();
    for reverse in [false, true] {
        let expected = if reverse { vec![2, 1] } else { vec![1, 2] };
        let mut cursor = if reverse {
            map.cursor_rev().unwrap()
        } else {
            map.cursor().unwrap()
        };
        for position in 0..expected.len() {
            assert_eq!(cursor.stack_depth(), ITER_STACK_CAPACITY);
            let checkpoint = cursor.checkpoint().unwrap();
            let decoded = checkpoint.decode().unwrap();
            assert_eq!(decoded.route_depth, LEVELS);
            assert_eq!(decoded.packed_path, 0);
            assert_eq!(decoded.kind, CursorCheckpointKind::Collision);
            assert_eq!(decoded.collision_ordinal, position);
            let resumed = map.cursor_from_checkpoint(checkpoint).unwrap();
            assert_eq!(resumed.stack_depth(), ITER_STACK_CAPACITY);
            assert_eq!(resumed.heap_reserved_bytes(), 0);
            assert_eq!(resumed_cursor_keys(resumed), expected[position..].to_vec());
            cursor.advance().unwrap();
        }
        assert!(cursor.checkpoint().is_none());
    }

    let full_physical_path = {
        let first = Arc::new(Entry {
            hash: hash(u64::MAX),
            key: 11,
            value: 111,
        });
        let second = Arc::new(Entry {
            hash: hash(u64::MAX),
            key: 12,
            value: 112,
        });
        let mut child = Child::Collision(Arc::new(CollisionNode {
            hash: hash(u64::MAX),
            entries: test_collision_sequence(vec![first, second]),
        }));
        let mut next_key = 100_u64;
        for depth in (1..LEVELS).rev() {
            let prefix = (1_u64 << (depth * BITS_PER_LEVEL as usize)) - 1;
            let mut children = Vec::with_capacity(FANOUT);
            for ordinal in 0..FANOUT - 1 {
                let route = prefix | ((ordinal as u64) << (depth * BITS_PER_LEVEL as usize));
                children.push(Child::Entry(Arc::new(Entry {
                    hash: hash(route),
                    key: next_key,
                    value: next_key + 1_000,
                })));
                next_key += 1;
            }
            children.push(child);
            child = Child::Node(Arc::new(BitmapNode {
                bitmap: u16::MAX,
                children: children.into_boxed_slice(),
            }));
        }
        let mut head = Vec::with_capacity(FANOUT);
        for ordinal in 0..FANOUT - 1 {
            head.push(Child::Entry(Arc::new(Entry {
                hash: hash(ordinal as u64),
                key: next_key,
                value: next_key + 1_000,
            })));
            next_key += 1;
        }
        head.push(child);
        OtpHamtMap {
            root: Some(Arc::new(HeadNode::Array16(head.into_boxed_slice()))),
            len: (FANOUT - 1) * LEVELS + 2,
        }
    };
    let mut cursor = full_physical_path.cursor().unwrap();
    for _ in 0..(FANOUT - 1) * LEVELS {
        cursor.advance().unwrap();
    }
    assert_eq!(cursor.current().map(Entry::key), Some(&11));
    let checkpoint = cursor.checkpoint().unwrap();
    let decoded = checkpoint.decode().unwrap();
    assert_eq!(decoded.route_depth, LEVELS);
    assert_eq!(decoded.packed_path, u64::MAX);
    assert_eq!(
        full_physical_path
            .cursor_from_checkpoint(checkpoint)
            .unwrap()
            .current()
            .map(Entry::key),
        Some(&11)
    );
}

#[test]
fn owning_cursor_keeps_its_exact_version_and_current_entry_alive() {
    let drops = Arc::new(AtomicUsize::new(0));
    let mut map = OtpHamtMap::new();
    for identity in 1..=3 {
        map = map
            .insert(
                hash(7),
                tracked(identity, identity, &drops),
                tracked(identity + 100, identity + 100, &drops),
                InsertPolicy::Put,
                &TrackedSemantics,
                &mut (),
                &TrackedValueIdentity,
            )
            .unwrap()
            .map;
    }
    let root = map.root.as_ref().unwrap().clone();
    let root_before = Arc::strong_count(&root);
    let query = tracked(20, 1, &Arc::new(AtomicUsize::new(0)));
    let first = map
        .get(hash(7), &query, &TrackedSemantics, &mut ())
        .unwrap()
        .entry
        .unwrap();
    let entry_before = Arc::strong_count(&first);
    let mut cursor = map.cursor().unwrap();
    assert_eq!(Arc::strong_count(&root), root_before + 1);
    assert_eq!(Arc::strong_count(&first), entry_before + 1);
    let checkpoint = cursor.checkpoint().unwrap();
    let checkpoint_copy = checkpoint;
    let checkpoint_limbs = checkpoint.to_number_limbs();
    assert_eq!(Arc::strong_count(&root), root_before + 1);
    assert_eq!(Arc::strong_count(&first), entry_before + 1);
    let resumed = map.cursor_from_checkpoint(checkpoint_copy).unwrap();
    assert_eq!(
        resumed.current().map(|entry| entry.key().identity),
        cursor.current().map(|entry| entry.key().identity)
    );
    assert_eq!(Arc::strong_count(&root), root_before + 2);
    assert_eq!(Arc::strong_count(&first), entry_before + 2);
    drop((resumed, checkpoint_limbs));
    assert_eq!(Arc::strong_count(&root), root_before + 1);
    assert_eq!(Arc::strong_count(&first), entry_before + 1);

    let removal = map
        .remove(hash(7), &query, &TrackedSemantics, &mut ())
        .unwrap();
    assert_eq!(cursor.current().unwrap().key().identity, 1);
    drop((removal, map));
    assert_eq!(drops.load(AtomicOrdering::SeqCst), 0);
    assert_eq!(Arc::strong_count(&root), 2);
    assert_eq!(Arc::strong_count(&first), 3);

    assert!(cursor.advance().unwrap());
    assert_eq!(cursor.current().unwrap().key().identity, 2);
    assert_eq!(Arc::strong_count(&first), 2);
    assert!(cursor.advance().unwrap());
    assert_eq!(cursor.current().unwrap().key().identity, 3);
    assert_eq!(Arc::strong_count(&root), 2);
    assert!(!cursor.advance().unwrap());
    assert!(cursor.current().is_none());
    assert_eq!(cursor.stack_depth(), 0);
    assert_eq!(Arc::strong_count(&root), 1);
    drop((cursor, root, first, query));
    assert_eq!(drops.load(AtomicOrdering::SeqCst), 6);
}

#[test]
fn owning_cursor_drop_and_cross_thread_move_release_once() {
    let drops = Arc::new(AtomicUsize::new(0));
    let map = OtpHamtMap::new()
        .insert(
            hash(1),
            tracked(1, 1, &drops),
            tracked(101, 101, &drops),
            InsertPolicy::Put,
            &TrackedSemantics,
            &mut (),
            &TrackedValueIdentity,
        )
        .unwrap()
        .map;
    let cursor = map.cursor().unwrap();
    drop(map);
    assert_eq!(drops.load(AtomicOrdering::SeqCst), 0);
    drop(cursor);
    assert_eq!(drops.load(AtomicOrdering::SeqCst), 2);

    let map = insert_u64(&OtpHamtMap::new(), hash(1), 1, 101, InsertPolicy::Put)
        .unwrap()
        .map;
    let cursor = map.cursor().unwrap();
    drop(map);
    let key = std::thread::spawn(move || *cursor.current().unwrap().key())
        .join()
        .unwrap();
    assert_eq!(key, 1);
}

#[test]
fn owning_cursor_weakly_proves_replaced_value_and_old_version_retention() {
    struct ArcIdentity;
    impl ValueIdentity<Arc<()>> for ArcIdentity {
        fn identical(&self, left: &Arc<()>, right: &Arc<()>) -> bool {
            Arc::ptr_eq(left, right)
        }
    }

    let old_value = Arc::new(());
    let old_weak = Arc::downgrade(&old_value);
    let map = OtpHamtMap::new()
        .insert(
            hash(1),
            1,
            old_value,
            InsertPolicy::Put,
            &U64Semantics,
            &mut (),
            &ArcIdentity,
        )
        .unwrap()
        .map;
    let mut cursor = map.cursor().unwrap();
    let new_value = Arc::new(());
    let new_weak = Arc::downgrade(&new_value);
    let replacement = map
        .insert(
            hash(1),
            1,
            new_value,
            InsertPolicy::Put,
            &U64Semantics,
            &mut (),
            &ArcIdentity,
        )
        .unwrap();
    drop((replacement, map));
    assert!(new_weak.upgrade().is_none());
    assert!(old_weak.upgrade().is_some());
    assert_eq!(cursor.current().map(Entry::key), Some(&1));
    assert!(!cursor.advance().unwrap());
    assert!(cursor.current().is_none());
    assert!(old_weak.upgrade().is_none());
}

#[test]
fn owning_cursor_rejects_every_malformed_private_topology() {
    fn singleton_node(child: Child<u64, u64>) -> Child<u64, u64> {
        Child::Node(Arc::new(BitmapNode {
            bitmap: 1,
            children: vec![child].into_boxed_slice(),
        }))
    }

    let entry = || {
        Arc::new(Entry {
            hash: hash(0),
            key: 1,
            value: 101,
        })
    };
    let invalid_root_len = OtpHamtMap::<u64, u64> { root: None, len: 1 };
    assert!(matches!(
        invalid_root_len.cursor(),
        Err(OtpHamtError::Invariant("cursor root and length disagree"))
    ));

    let invalid_bitmap = OtpHamtMap {
        root: Some(Arc::new(HeadNode::Bitmap(BitmapNode {
            bitmap: 3,
            children: vec![Child::Entry(entry())].into_boxed_slice(),
        }))),
        len: 1,
    };
    assert!(matches!(
        invalid_bitmap.cursor(),
        Err(OtpHamtError::Invariant("invalid cursor head bitmap"))
    ));

    let invalid_array = OtpHamtMap {
        root: Some(Arc::new(HeadNode::Array16(
            vec![Child::Entry(entry())].into_boxed_slice(),
        ))),
        len: 1,
    };
    assert!(matches!(
        invalid_array.cursor_rev(),
        Err(OtpHamtError::Invariant(
            "cursor array head is not exactly sixteen children"
        ))
    ));

    let invalid_collision = OtpHamtMap {
        root: Some(Arc::new(HeadNode::Bitmap(BitmapNode {
            bitmap: 1,
            children: vec![Child::Collision(Arc::new(CollisionNode {
                hash: hash(0),
                entries: CollisionSequence {
                    len: 1,
                    root: Arc::new(CollisionSequenceNode::Leaf {
                        entries: vec![entry()].into_boxed_slice(),
                    }),
                },
            }))]
            .into_boxed_slice(),
        }))),
        len: 1,
    };
    assert!(matches!(
        invalid_collision.cursor(),
        Err(OtpHamtError::Invariant(
            "collision sequence root length is invalid"
        ))
    ));

    let mismatched_collision = OtpHamtMap {
        root: Some(Arc::new(HeadNode::Bitmap(BitmapNode {
            bitmap: 1,
            children: vec![Child::Collision(Arc::new(CollisionNode {
                hash: hash(7),
                entries: test_collision_sequence(vec![entry(), entry()]),
            }))]
            .into_boxed_slice(),
        }))),
        len: 2,
    };
    assert!(matches!(
        mismatched_collision.cursor_rev(),
        Err(OtpHamtError::Invariant("invalid cursor collision node"))
    ));

    let invalid_internal = OtpHamtMap {
        root: Some(Arc::new(HeadNode::Bitmap(BitmapNode {
            bitmap: 1,
            children: vec![Child::Node(Arc::new(BitmapNode {
                bitmap: 3,
                children: vec![Child::Entry(entry())].into_boxed_slice(),
            }))]
            .into_boxed_slice(),
        }))),
        len: 1,
    };
    assert!(matches!(
        invalid_internal.cursor(),
        Err(OtpHamtError::Invariant("invalid cursor internal bitmap"))
    ));

    let wrong_count = OtpHamtMap {
        root: Some(Arc::new(HeadNode::Bitmap(BitmapNode {
            bitmap: 1,
            children: vec![Child::Entry(entry())].into_boxed_slice(),
        }))),
        len: 2,
    };
    let mut cursor = wrong_count.cursor().unwrap();
    assert!(matches!(
        cursor.advance(),
        Err(OtpHamtError::Invariant(
            "cursor entry count disagrees with map length"
        ))
    ));

    let mut two = OtpHamtMap::new();
    for key in 1..=2 {
        two = insert_u64(&two, hash(key), key, key + 100, InsertPolicy::Put)
            .unwrap()
            .map;
    }
    let mut overflow = two.cursor().unwrap();
    overflow.core.visited = usize::MAX;
    assert!(matches!(
        overflow.advance(),
        Err(OtpHamtError::Invariant("cursor entry count overflow"))
    ));

    let mut child = Child::Entry(entry());
    for _ in 0..LEVELS {
        child = singleton_node(child);
    }
    for reverse in [false, true] {
        let too_deep = OtpHamtMap {
            root: Some(Arc::new(HeadNode::Bitmap(BitmapNode {
                bitmap: 1,
                children: vec![child.clone()].into_boxed_slice(),
            }))),
            len: 1,
        };
        let result = if reverse {
            too_deep.cursor_rev()
        } else {
            too_deep.cursor()
        };
        assert!(matches!(
            result,
            Err(OtpHamtError::Invariant(
                "cursor bitmap exceeds the 64-bit route"
            ))
        ));
    }
    assert_eq!(deepest_collision_map().cursor().unwrap().stack_depth(), 17);
}

#[test]
fn collision_sequence_validator_rejects_every_b_plus_invariant() {
    let route = hash(7);
    let leaves = |count: usize, occupancy: usize| {
        (0..count)
            .map(|index| test_u64_collision_leaf(route, (index * occupancy) as u64, occupancy))
            .collect::<Vec<_>>()
    };
    let branch_level = |count: usize, occupancy: usize| {
        (0..count)
            .map(|index| {
                test_collision_branch(
                    8 * occupancy,
                    1,
                    (0..occupancy)
                        .map(|leaf| {
                            test_u64_collision_leaf(route, (index * 1_000 + leaf * 8) as u64, 8)
                        })
                        .collect(),
                )
            })
            .collect::<Vec<_>>()
    };

    let malformed = vec![
        (
            CollisionSequence {
                len: 17,
                root: test_u64_collision_leaf(route, 0, 16),
            },
            "collision sequence root length is invalid",
        ),
        (
            CollisionSequence {
                len: 8,
                root: test_collision_branch(8, 1, leaves(1, 8)),
            },
            "collision sequence node occupancy is invalid",
        ),
        (
            CollisionSequence {
                len: 17,
                root: test_u64_collision_leaf(route, 0, 17),
            },
            "collision sequence node occupancy is invalid",
        ),
        (
            CollisionSequence {
                len: 14,
                root: test_collision_branch(14, 1, leaves(2, 7)),
            },
            "collision sequence node occupancy is invalid",
        ),
        (
            CollisionSequence {
                len: 34,
                root: test_collision_branch(34, 1, leaves(2, 17)),
            },
            "collision sequence node occupancy is invalid",
        ),
        (
            CollisionSequence {
                len: 2 * 7 * 8,
                root: test_collision_branch(2 * 7 * 8, 2, branch_level(2, 7)),
            },
            "collision sequence node occupancy is invalid",
        ),
        (
            CollisionSequence {
                len: 2 * 17 * 8,
                root: test_collision_branch(2 * 17 * 8, 2, branch_level(2, 17)),
            },
            "collision sequence node occupancy is invalid",
        ),
        (
            CollisionSequence {
                len: 17,
                root: test_collision_branch(17, 1, leaves(2, 8)),
            },
            "collision sequence branch child lengths disagree",
        ),
        (
            CollisionSequence {
                len: 16,
                root: test_collision_branch(16, 2, leaves(2, 8)),
            },
            "collision sequence branch leaf depths disagree",
        ),
        (
            CollisionSequence {
                len: 16,
                root: test_collision_branch(16, 0, leaves(2, 8)),
            },
            "collision sequence branch height is invalid",
        ),
        (
            CollisionSequence {
                len: 16,
                root: test_collision_branch(16, COLLISION_SEQUENCE_STACK_CAPACITY, leaves(2, 8)),
            },
            "collision sequence branch height is invalid",
        ),
        (
            CollisionSequence {
                len: usize::MAX,
                root: test_collision_branch(
                    usize::MAX,
                    2,
                    vec![
                        test_collision_branch(usize::MAX, 1, leaves(8, 8)),
                        test_collision_branch(64, 1, leaves(8, 8)),
                    ],
                ),
            },
            "collision sequence branch length overflow",
        ),
        (
            CollisionSequence {
                len: 2,
                root: test_u64_collision_leaf(hash(8), 0, 2),
            },
            "collision sequence entry hash differs from its node",
        ),
    ];

    for (case, (sequence, message)) in malformed.into_iter().enumerate() {
        assert_eq!(
            validate_collision_sequence(&sequence, route),
            Err(message),
            "malformed collision sequence case {case}"
        );
        for reverse in [false, true] {
            let map = test_collision_map(
                route,
                CollisionSequence {
                    len: sequence.len,
                    root: Arc::clone(&sequence.root),
                },
            );
            let result = if reverse {
                map.cursor_rev()
            } else {
                map.cursor()
            };
            assert!(matches!(result, Err(OtpHamtError::Invariant(_))));
        }
    }

    let valid = test_collision_map(
        route,
        test_collision_sequence(
            (0..14)
                .map(|key| {
                    Arc::new(Entry {
                        hash: route,
                        key,
                        value: key + 100,
                    })
                })
                .collect(),
        ),
    );
    let forward = valid.cursor().unwrap().checkpoint().unwrap();
    let reverse = valid.cursor_rev().unwrap().checkpoint().unwrap();
    let invalid_path = test_collision_map(
        route,
        CollisionSequence {
            len: 14,
            root: test_collision_branch(14, 1, leaves(2, 7)),
        },
    );
    for checkpoint in [forward, reverse] {
        assert!(matches!(
            invalid_path.entry_from_checkpoint(checkpoint),
            Err(OtpHamtResumeError::Invariant(
                "checkpoint collision path is structurally invalid"
            ))
        ));
    }
}

#[test]
fn collision_sequence_bulk_boundaries_preserve_occupancy_and_order() {
    let route = hash(7);
    for len in [2, 8, 9, 16, 17, 24, 31, 32, 33, 128, 129, 256, 257] {
        let sequence = test_u64_collision_sequence(route, len);
        assert_eq!(validate_collision_sequence(&sequence, route), Ok(()));
        assert_eq!(sequence.len, len);
        assert_eq!(
            sequence.iter().map(|entry| entry.key).collect::<Vec<_>>(),
            (0..len as u64).collect::<Vec<_>>()
        );
        assert_eq!(
            CollisionSequenceIter::new(&sequence, IterDirection::Reverse, 0)
                .unwrap()
                .map(|entry| entry.key)
                .collect::<Vec<_>>(),
            (0..len as u64).rev().collect::<Vec<_>>()
        );
    }

    let split = test_u64_collision_sequence(route, 17);
    let CollisionSequenceNode::Branch { children, .. } = split.root.as_ref() else {
        panic!("seventeen entries must split the root leaf");
    };
    assert_eq!(
        children
            .iter()
            .map(|child| child.occupancy())
            .collect::<Vec<_>>(),
        vec![9, 8]
    );
    let deep = test_u64_collision_sequence(route, 257);
    assert_eq!(deep.root.height(), 2);
    let CollisionSequenceNode::Branch { children, .. } = deep.root.as_ref() else {
        panic!("two hundred fifty-seven entries must have a branch root");
    };
    assert_eq!(children.len(), 2);
    assert!(
        children
            .iter()
            .all(|child| (8..=9).contains(&child.occupancy()))
    );
}

#[test]
fn collision_sequence_mutation_faults_preserve_source_and_incoming_authority() {
    fn fault_insert(
        source: &CollisionSequence<u64, u64>,
        index: usize,
        incoming: &Arc<Entry<u64, u64>>,
    ) -> CollisionSequence<u64, u64> {
        let source_root = Arc::clone(&source.root);
        for reserve_ordinal in 0..128 {
            let mut control = InsertPrepareControl::fail_reserve(reserve_ordinal);
            let result: Result<_, OtpHamtError<Infallible>> =
                source.insert(index, incoming, &mut control);
            match result {
                Ok(sequence) => {
                    assert!(reserve_ordinal > 0);
                    assert!(Arc::ptr_eq(&source.root, &source_root));
                    assert_eq!(Arc::strong_count(incoming), 2);
                    return sequence;
                }
                Err(OtpHamtError::Storage(_)) => {
                    assert!(Arc::ptr_eq(&source.root, &source_root));
                    assert_eq!(Arc::strong_count(incoming), 1);
                }
                Err(error) => panic!("unexpected insert fault: {error:?}"),
            }
        }
        panic!("collision insertion never passed its final reserve seam");
    }

    fn fault_remove(
        source: &CollisionSequence<u64, u64>,
        index: usize,
    ) -> CollisionSequence<u64, u64> {
        let source_root = Arc::clone(&source.root);
        let removed = Arc::clone(source.get(index).unwrap());
        for reserve_ordinal in 0..128 {
            let mut control = RemovePrepareControl::fail_reserve(reserve_ordinal);
            let result: Result<_, OtpHamtError<Infallible>> = source.remove(index, &mut control);
            match result {
                Ok(sequence) => {
                    assert!(reserve_ordinal > 0);
                    assert!(Arc::ptr_eq(&source.root, &source_root));
                    assert!(Arc::ptr_eq(source.get(index).unwrap(), &removed));
                    return sequence;
                }
                Err(OtpHamtError::Storage(_)) => {
                    assert!(Arc::ptr_eq(&source.root, &source_root));
                    assert!(Arc::ptr_eq(source.get(index).unwrap(), &removed));
                }
                Err(error) => panic!("unexpected remove fault: {error:?}"),
            }
        }
        panic!("collision removal never passed its final reserve seam");
    }

    let route = hash(7);
    for width in [16, 256] {
        let source = test_u64_collision_sequence(route, width);
        let incoming = Arc::new(Entry {
            hash: route,
            key: width as u64,
            value: width as u64 + 100,
        });
        let inserted = fault_insert(&source, width, &incoming);
        assert_eq!(inserted.len, width + 1);
        assert_eq!(inserted.get(width).unwrap().key, width as u64);
        assert_eq!(validate_collision_sequence(&inserted, route), Ok(()));
    }

    let leaf_borrow_left = test_u64_collision_sequence(route, 17);
    let leaf_borrow_left = fault_remove(&leaf_borrow_left, 9);
    assert_eq!(
        validate_collision_sequence(&leaf_borrow_left, route),
        Ok(())
    );
    let CollisionSequenceNode::Branch { children, .. } = leaf_borrow_left.root.as_ref() else {
        panic!("leaf borrow must retain the branch root");
    };
    assert_eq!(
        children
            .iter()
            .map(|child| child.occupancy())
            .collect::<Vec<_>>(),
        vec![8, 8]
    );

    let leaf_borrow_right = CollisionSequence {
        len: 17,
        root: test_collision_branch(
            17,
            1,
            vec![
                test_u64_collision_leaf(route, 0, 8),
                test_u64_collision_leaf(route, 8, 9),
            ],
        ),
    };
    let leaf_borrow_right = fault_remove(&leaf_borrow_right, 0);
    assert_eq!(
        validate_collision_sequence(&leaf_borrow_right, route),
        Ok(())
    );
    let CollisionSequenceNode::Branch { children, .. } = leaf_borrow_right.root.as_ref() else {
        panic!("leaf borrow must retain the branch root");
    };
    assert_eq!(
        children
            .iter()
            .map(|child| child.occupancy())
            .collect::<Vec<_>>(),
        vec![8, 8]
    );

    let borrow_right = test_u64_two_level_collision_sequence(route, &[8, 9]);
    let borrow_right = fault_remove(&borrow_right, 0);
    assert_eq!(validate_collision_sequence(&borrow_right, route), Ok(()));
    let CollisionSequenceNode::Branch { children, .. } = borrow_right.root.as_ref() else {
        panic!("branch borrow must retain the two-level root");
    };
    assert_eq!(
        children
            .iter()
            .map(|child| child.occupancy())
            .collect::<Vec<_>>(),
        vec![8, 8]
    );

    let borrow_left = test_u64_two_level_collision_sequence(route, &[9, 8]);
    let borrow_left = fault_remove(&borrow_left, 9 * 8);
    assert_eq!(validate_collision_sequence(&borrow_left, route), Ok(()));
    let CollisionSequenceNode::Branch { children, .. } = borrow_left.root.as_ref() else {
        panic!("branch borrow must retain the two-level root");
    };
    assert_eq!(
        children
            .iter()
            .map(|child| child.occupancy())
            .collect::<Vec<_>>(),
        vec![8, 8]
    );

    let merge = test_u64_two_level_collision_sequence(route, &[8, 8]);
    let merged = fault_remove(&merge, 0);
    assert_eq!(validate_collision_sequence(&merged, route), Ok(()));
    assert_eq!(merged.root.height(), 1);
    assert_eq!(merged.root.occupancy(), 15);
}

#[test]
fn resumed_cursor_separates_checkpoint_errors_from_private_invariants() {
    let mut valid_collision = OtpHamtMap::new();
    for key in 1..=2 {
        valid_collision = insert_u64(&valid_collision, hash(7), key, key + 100, InsertPolicy::Put)
            .unwrap()
            .map;
    }
    let first_checkpoint = valid_collision.cursor().unwrap().checkpoint().unwrap();
    let mut second_cursor = valid_collision.cursor().unwrap();
    second_cursor.advance().unwrap();
    let second_checkpoint = second_cursor.checkpoint().unwrap();

    let valid_first = Arc::new(Entry {
        hash: hash(7),
        key: 1,
        value: 101,
    });
    let invalid_second = Arc::new(Entry {
        hash: hash(8),
        key: 2,
        value: 102,
    });
    let mut corrupt_child = Child::Collision(Arc::new(CollisionNode {
        hash: hash(7),
        entries: test_collision_sequence(vec![valid_first, invalid_second]),
    }));
    for depth in (1..LEVELS).rev() {
        corrupt_child = Child::Node(Arc::new(BitmapNode {
            bitmap: route_bit(hash(7), depth),
            children: vec![corrupt_child].into_boxed_slice(),
        }));
    }
    let late_corruption = OtpHamtMap {
        root: Some(Arc::new(HeadNode::Bitmap(BitmapNode {
            bitmap: 1 << 7,
            children: vec![corrupt_child].into_boxed_slice(),
        }))),
        len: 2,
    };
    let mut resumed = late_corruption
        .cursor_from_checkpoint(first_checkpoint)
        .unwrap();
    assert_eq!(resumed.current().map(Entry::key), Some(&1));
    assert!(matches!(
        resumed.advance(),
        Err(OtpHamtResumeError::Invariant(
            "invalid cursor collision node"
        ))
    ));
    assert!(matches!(
        late_corruption.cursor_from_checkpoint(second_checkpoint),
        Err(OtpHamtResumeError::Invariant(
            "invalid cursor collision node"
        ))
    ));

    let mut absent_collision_entry = first_checkpoint;
    absent_collision_entry.collision_ordinal = 2;
    assert!(matches!(
        valid_collision.cursor_from_checkpoint(absent_collision_entry),
        Err(OtpHamtResumeError::InvalidCheckpoint(_))
    ));

    let singleton = insert_u64(&OtpHamtMap::new(), hash(0), 1, 101, InsertPolicy::Put)
        .unwrap()
        .map;
    let singleton_checkpoint = singleton.cursor().unwrap().checkpoint().unwrap();
    let malformed_root = OtpHamtMap::<u64, u64> { root: None, len: 2 };
    assert!(matches!(
        malformed_root.cursor_from_checkpoint(singleton_checkpoint),
        Err(OtpHamtResumeError::Invariant(
            "cursor root and length disagree"
        ))
    ));
    let malformed_bitmap = OtpHamtMap {
        root: Some(Arc::new(HeadNode::Bitmap(BitmapNode {
            bitmap: 3,
            children: vec![Child::Entry(Arc::new(Entry {
                hash: hash(0),
                key: 1,
                value: 101,
            }))]
            .into_boxed_slice(),
        }))),
        len: 1,
    };
    assert!(matches!(
        malformed_bitmap.cursor_from_checkpoint(singleton_checkpoint),
        Err(OtpHamtResumeError::Invariant("invalid cursor head bitmap"))
    ));

    let mut two_slots = OtpHamtMap::new();
    for key in 0..2 {
        two_slots = insert_u64(&two_slots, hash(key), key, key + 100, InsertPolicy::Put)
            .unwrap()
            .map;
    }
    let mut second_slot = two_slots.cursor().unwrap();
    second_slot.advance().unwrap();
    let second_slot_checkpoint = second_slot.checkpoint().unwrap();
    assert!(matches!(
        valid_collision.cursor_from_checkpoint(second_slot_checkpoint),
        Err(OtpHamtResumeError::InvalidCheckpoint(_))
    ));
}

#[test]
fn forged_resume_visit_counts_fail_as_invalid_checkpoints() {
    let mut map = OtpHamtMap::new();
    for key in 0..2 {
        map = insert_u64(&map, hash(key), key, key + 100, InsertPolicy::Put)
            .unwrap()
            .map;
    }

    let mut first = map.cursor().unwrap();
    let mut ahead = first.checkpoint().unwrap();
    ahead.visited = 2;
    let mut resumed_ahead = map.cursor_from_checkpoint(ahead).unwrap();
    assert!(matches!(
        resumed_ahead.advance(),
        Err(OtpHamtResumeError::InvalidCheckpoint(
            "cursor found more entries than map length"
        ))
    ));

    first.advance().unwrap();
    let mut behind = first.checkpoint().unwrap();
    behind.visited = 1;
    let mut resumed_behind = map.cursor_from_checkpoint(behind).unwrap();
    assert!(matches!(
        resumed_behind.advance(),
        Err(OtpHamtResumeError::InvalidCheckpoint(
            "cursor entry count disagrees with map length"
        ))
    ));
}

#[test]
fn owning_cursor_has_fixed_typed_storage_and_drop_roles() {
    assert_eq!(size_of::<OwningCursorContainer<u64, u64>>(), 16);
    assert_eq!(align_of::<OwningCursorContainer<u64, u64>>(), 8);
    assert_eq!(
        size_of::<CursorFrame<OwningCursorContainer<u64, u64>>>(),
        32
    );
    assert_eq!(
        align_of::<CursorFrame<OwningCursorContainer<u64, u64>>>(),
        8
    );
    assert_eq!(
        size_of::<
            CursorAccessStep<
                OwningCursorContainer<u64, u64>,
                OwningCollisionCursor<u64, u64>,
                Arc<Entry<u64, u64>>,
            >,
        >(),
        376
    );
    assert_eq!(
        align_of::<
            CursorAccessStep<
                OwningCursorContainer<u64, u64>,
                OwningCollisionCursor<u64, u64>,
                Arc<Entry<u64, u64>>,
            >,
        >(),
        8
    );
    assert!(core::mem::needs_drop::<
        CursorFrame<OwningCursorContainer<u64, u64>>,
    >());
    assert!(core::mem::needs_drop::<OtpHamtCursor<u64, u64>>());
    assert_eq!(size_of::<OtpHamtCursor<u64, u64>>(), 968);
    assert_eq!(align_of::<OtpHamtCursor<u64, u64>>(), 8);
    assert_eq!(size_of::<OtpHamtResumedCursor<u64, u64>>(), 968);
    assert_eq!(align_of::<OtpHamtResumedCursor<u64, u64>>(), 8);
    assert_eq!(size_of::<OtpHamtIter<'static, u64, u64>>(), 976);
    assert_eq!(align_of::<OtpHamtIter<'static, u64, u64>>(), 8);
    assert_eq!(size_of::<OtpHamtCursorCheckpoint>(), 40);
    assert_eq!(align_of::<OtpHamtCursorCheckpoint>(), 8);
    assert!(!core::mem::needs_drop::<OtpHamtCursorCheckpoint>());
    assert_eq!(size_of::<OtpHamtResumeError>(), 24);
    assert_eq!(align_of::<OtpHamtResumeError>(), 8);
    assert!(core::mem::needs_drop::<OtpHamtResumedCursor<u64, u64>>());
}

#[test]
fn consuming_visitor_reports_inline_and_spilled_frontiers_exactly() {
    assert_eq!(size_of::<OtpHamtConsumingItem<u64, u64>>(), 16);
    assert_eq!(align_of::<OtpHamtConsumingItem<u64, u64>>(), 8);
    assert_eq!(size_of::<OtpHamtConsumingVisitor<u64, u64>>(), 528);
    assert_eq!(align_of::<OtpHamtConsumingVisitor<u64, u64>>(), 8);

    let mut empty = OtpHamtConsumingVisitor::<u64, u64>::new(OtpHamtMap::new());
    let empty_report = empty.drain(|_, _, _| unreachable!());
    assert_eq!(empty_report.visitor_inline_bytes, 528);
    assert_eq!(empty_report.inline_frontier_capacity, 32);
    assert_eq!(empty_report.frontier_peak, 0);
    assert_eq!(empty_report.spill_capacity, 0);
    assert_eq!(empty_report.spill_known_payload_bytes, 0);
    assert_eq!(empty_report.allocator_header_bytes, None);
    assert_eq!(empty_report.rss_bytes, None);

    let mut collision = OtpHamtMap::new();
    for key in 0..65_u64 {
        collision = insert_u64(&collision, hash(7), key, key + 100, InsertPolicy::Put)
            .unwrap()
            .map;
    }
    let mut visited = Vec::new();
    let mut visitor = OtpHamtConsumingVisitor::new(collision);
    let report = visitor.drain(|key, value, _| visited.push((key, value)));
    visited.sort_unstable();
    assert_eq!(
        visited,
        (0..65).map(|key| (key, key + 100)).collect::<Vec<_>>()
    );
    assert_eq!(report.visitor_inline_bytes, 528);
    assert_eq!(report.inline_frontier_capacity, 32);
    assert_eq!(report.frontier_peak, COLLISION_SEQUENCE_FANOUT);
    assert_eq!(report.spill_capacity, 0);
    assert_eq!(report.spill_known_payload_bytes, 0);
    assert_eq!(report.allocator_header_bytes, None);
    assert_eq!(report.rss_bytes, None);
}

#[test]
fn consuming_visitor_drains_shared_collision_sequence_versions_once() {
    let drops = Arc::new(AtomicUsize::new(0));
    let mut source = OtpHamtMap::new();
    for key in 0..257_u64 {
        source = source
            .insert(
                hash(7),
                tracked(key, key, &drops),
                tracked(1_000 + key, 1_000 + key, &drops),
                InsertPolicy::Put,
                &TrackedSemantics,
                &mut (),
                &TrackedValueIdentity,
            )
            .unwrap()
            .map;
    }
    let mutation = source
        .insert(
            hash(7),
            tracked(10_128, 128, &drops),
            tracked(20_128, 20_128, &drops),
            InsertPolicy::Put,
            &TrackedSemantics,
            &mut (),
            &TrackedValueIdentity,
        )
        .unwrap();
    let OtpHamtMutation {
        map: changed,
        previous,
        inserted,
        report: _,
        unused,
    } = mutation;
    assert!(!inserted);
    assert!(unused.is_none());
    drop(previous);
    assert_eq!(drops.load(AtomicOrdering::SeqCst), 0);

    let source_sequence_nodes = source
        .physical_events()
        .filter_map(|event| event.allocation_identity())
        .filter(|identity| matches!(identity.kind, 4 | 5))
        .collect::<HashSet<_>>();
    let changed_sequence_nodes = changed
        .physical_events()
        .filter_map(|event| event.allocation_identity())
        .filter(|identity| matches!(identity.kind, 4 | 5))
        .collect::<HashSet<_>>();
    assert!(
        source_sequence_nodes
            .intersection(&changed_sequence_nodes)
            .count()
            > 0
    );

    let mut visitor = OtpHamtConsumingVisitor::new(source);
    visitor.push_map(changed);
    let mut entries = 0_usize;
    let report = visitor.drain(|_, _, _| entries += 1);
    assert_eq!(entries, 258);
    assert_eq!(drops.load(AtomicOrdering::SeqCst), 516);
    assert_eq!(report.frontier_peak, 26);
    assert_eq!(report.spill_capacity, 0);
}

#[test]
fn collision_cursor_validation_and_iteration_work_are_linear() {
    const ROWS: usize = 100_000;
    let entries = (0..ROWS)
        .map(|key| {
            Arc::new(Entry {
                hash: hash(7),
                key: key as u64,
                value: key as u64 + 100,
            })
        })
        .collect::<Vec<_>>()
        .into_boxed_slice();
    let map = OtpHamtMap {
        root: Some(Arc::new(HeadNode::Bitmap(BitmapNode {
            bitmap: 1 << 7,
            children: vec![Child::Collision(Arc::new(CollisionNode {
                hash: hash(7),
                entries: test_collision_sequence(entries.into_vec()),
            }))]
            .into_boxed_slice(),
        }))),
        len: ROWS,
    };

    CURSOR_COLLISION_VALIDATION_VISITS.set(0);
    assert_eq!(map.iter().count(), ROWS);
    assert_eq!(CURSOR_COLLISION_VALIDATION_VISITS.get(), ROWS);

    CURSOR_COLLISION_VALIDATION_VISITS.set(0);
    let mut cursor = map.cursor_rev().unwrap();
    let mut count = 0;
    while cursor.current().is_some() {
        count += 1;
        cursor.advance().unwrap();
    }
    assert_eq!(count, ROWS);
    assert_eq!(CURSOR_COLLISION_VALIDATION_VISITS.get(), ROWS);

    for reverse in [false, true] {
        CURSOR_COLLISION_VALIDATION_VISITS.set(0);
        let mut cursor = if reverse {
            map.cursor_rev().unwrap()
        } else {
            map.cursor().unwrap()
        };
        let mut resumed_positions = 0;
        while cursor.current().is_some() {
            let checkpoint = cursor.checkpoint().unwrap();
            let resumed = map.cursor_from_checkpoint(checkpoint).unwrap();
            assert_eq!(
                resumed.current().map(Entry::key),
                cursor.current().map(Entry::key)
            );
            drop(resumed);
            resumed_positions += 1;
            cursor.advance().unwrap();
        }
        assert_eq!(resumed_positions, ROWS);
        assert_eq!(CURSOR_COLLISION_VALIDATION_VISITS.get(), ROWS * 2);
    }
}

#[test]
fn one_nonunit_workspace_drives_point_and_bulk_semantics() {
    let semantics = BulkU64Semantics {
        comparator_equal: false,
    };
    let mut workspace = BulkU64Workspace::default();
    let empty = OtpHamtMap::<u64, u64>::new();
    assert_eq!(
        empty
            .get(hash(1), &1, &semantics, &mut workspace)
            .unwrap()
            .report
            .route_depth,
        0
    );
    assert_eq!(
        empty
            .remove(hash(1), &1, &semantics, &mut workspace)
            .unwrap()
            .report
            .route_depth,
        0
    );
    let first = empty
        .insert(
            hash(1),
            1,
            101,
            InsertPolicy::Put,
            &semantics,
            &mut workspace,
            &U64ValueIdentity,
        )
        .unwrap();
    assert_eq!(first.report.route_depth, 0);
    assert_eq!(
        (
            workspace.strict_eq_calls,
            workspace.compare_calls,
            workspace.strict_total_calls,
        ),
        (0, 0, 0)
    );

    let first = first.map;
    let missing = first.get(hash(2), &2, &semantics, &mut workspace).unwrap();
    assert!(missing.entry.is_none());
    assert_eq!(missing.report.route_depth, 1);
    let missing = first
        .remove(hash(2), &2, &semantics, &mut workspace)
        .unwrap();
    assert!(missing.removed.is_none());
    assert_eq!(missing.report.route_depth, 1);
    assert_eq!((workspace.strict_eq_calls, workspace.compare_calls), (0, 0));

    let point_rows = [(7, 1), (7, 2), (0x10, 3), (0x20, 4)];
    let mut point = OtpHamtMap::new();
    for (route, key) in point_rows {
        point = point
            .insert(
                hash(route),
                key,
                key + 100,
                InsertPolicy::Put,
                &semantics,
                &mut workspace,
                &U64ValueIdentity,
            )
            .unwrap()
            .map;
    }
    let before_bulk = (
        workspace.strict_eq_calls,
        workspace.compare_calls,
        workspace.strict_total_calls,
    );
    let bulk = bulk_ok(OtpHamtMap::build_preplanned(
        bulk_rows(&point_rows),
        &semantics,
        &mut workspace,
    ));
    assert_eq!(physical_trace(&point), physical_trace(&bulk));
    assert!(workspace.strict_total_calls > before_bulk.2);
    assert!(workspace.strict_eq_calls > before_bulk.0);
    assert!(workspace.compare_calls > before_bulk.1);
}

#[test]
fn point_workspace_failures_precede_reserves_and_return_exact_owners() {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Failure {
        WorkspaceStorage,
    }

    struct Workspace {
        calls: usize,
        fail_at: usize,
        scratch: Vec<u8>,
    }

    impl Workspace {
        fn touch(&mut self) -> Result<(), Failure> {
            let call = self.calls;
            self.calls += 1;
            if call == self.fail_at {
                return Err(Failure::WorkspaceStorage);
            }
            self.scratch
                .try_reserve_exact(1)
                .map_err(|_| Failure::WorkspaceStorage)?;
            self.scratch.push(0);
            Ok(())
        }
    }

    struct Semantics;
    impl KeySemantics<TrackedOwner> for Semantics {
        type Error = Failure;
        type Workspace = Workspace;

        fn strict_eq(
            &self,
            left: &TrackedOwner,
            right: &TrackedOwner,
            workspace: &mut Self::Workspace,
        ) -> Result<bool, Self::Error> {
            workspace.touch()?;
            Ok(left.semantic == right.semantic)
        }

        fn compare(
            &self,
            left: &TrackedOwner,
            right: &TrackedOwner,
            workspace: &mut Self::Workspace,
        ) -> Result<Ordering, Self::Error> {
            workspace.touch()?;
            Ok(left.semantic.cmp(&right.semantic))
        }
    }

    let source_drops = Arc::new(AtomicUsize::new(0));
    let mut map = OtpHamtMap::new();
    for identity in 1..=3 {
        map = map
            .insert(
                hash(7),
                tracked(identity, identity, &source_drops),
                tracked(identity + 100, identity + 100, &source_drops),
                InsertPolicy::Put,
                &TrackedSemantics,
                &mut (),
                &TrackedValueIdentity,
            )
            .unwrap()
            .map;
    }
    let root = map.root.as_ref().unwrap().clone();
    let root_count = Arc::strong_count(&root);
    let entry_counts = tracked_entry_arc_counts(&map);

    for fail_at in 0..6 {
        let input_drops = Arc::new(AtomicUsize::new(0));
        let key_identity = 20 + fail_at as u64;
        let value_identity = 120 + fail_at as u64;
        let mut workspace = Workspace {
            calls: 0,
            fail_at,
            scratch: Vec::new(),
        };
        let error = match map.insert_with_reserve_fault(
            hash(7),
            tracked(key_identity, 9, &input_drops),
            tracked(value_identity, 109, &input_drops),
            InsertPolicy::Put,
            &Semantics,
            &mut workspace,
            &TrackedValueIdentity,
            0,
        ) {
            Err(error) => error,
            Ok(_) => panic!("workspace failure must precede the armed HAMT reserve"),
        };
        assert!(matches!(
            error.cause(),
            OtpHamtError::Semantic(Failure::WorkspaceStorage)
        ));
        assert_eq!(workspace.calls, fail_at + 1);
        assert_eq!(input_drops.load(AtomicOrdering::SeqCst), 0);
        let (_, key, value) = error.into_parts();
        assert_eq!(
            (key.identity, value.identity),
            (key_identity, value_identity)
        );
        assert!(Arc::ptr_eq(map.root.as_ref().unwrap(), &root));
        assert_eq!(Arc::strong_count(&root), root_count);
        assert_eq!(tracked_entry_arc_counts(&map), entry_counts);
        assert_eq!(source_drops.load(AtomicOrdering::SeqCst), 0);
        drop((key, value));
        assert_eq!(input_drops.load(AtomicOrdering::SeqCst), 2);
    }
    drop((root, map));
    assert_eq!(source_drops.load(AtomicOrdering::SeqCst), 6);
}

#[test]
fn unchanged_point_tail_makes_no_callbacks_after_value_identity() {
    struct Semantics<'a> {
        armed: &'a std::cell::Cell<bool>,
        calls: &'a std::cell::Cell<usize>,
    }
    impl KeySemantics<u64> for Semantics<'_> {
        type Error = Infallible;
        type Workspace = ();

        fn strict_eq(
            &self,
            left: &u64,
            right: &u64,
            _workspace: &mut Self::Workspace,
        ) -> Result<bool, Self::Error> {
            assert!(
                !self.armed.get(),
                "strict equality ran after no-op identity"
            );
            self.calls.set(self.calls.get() + 1);
            Ok(left == right)
        }

        fn compare(
            &self,
            left: &u64,
            right: &u64,
            _workspace: &mut Self::Workspace,
        ) -> Result<Ordering, Self::Error> {
            assert!(!self.armed.get(), "comparison ran after no-op identity");
            self.calls.set(self.calls.get() + 1);
            Ok(left.cmp(right))
        }
    }

    struct ArmIdentity<'a> {
        armed: &'a std::cell::Cell<bool>,
        calls: &'a std::cell::Cell<usize>,
    }
    impl ValueIdentity<u64> for ArmIdentity<'_> {
        fn identical(&self, stored: &u64, incoming: &u64) -> bool {
            self.calls.set(self.calls.get() + 1);
            self.armed.set(true);
            stored == incoming
        }
    }

    let map = insert_u64(&OtpHamtMap::new(), hash(1), 1, 101, InsertPolicy::Put)
        .unwrap()
        .map;
    let source_root = map.root.as_ref().unwrap();
    let armed = std::cell::Cell::new(false);
    let semantic_calls = std::cell::Cell::new(0);
    let identity_calls = std::cell::Cell::new(0);
    let no_op = map
        .insert_with_reserve_fault(
            hash(1),
            1,
            101,
            InsertPolicy::Put,
            &Semantics {
                armed: &armed,
                calls: &semantic_calls,
            },
            &mut (),
            &ArmIdentity {
                armed: &armed,
                calls: &identity_calls,
            },
            0,
        )
        .expect("unchanged value must bypass the armed reserve");
    assert!(armed.get());
    assert_eq!(semantic_calls.get(), 1);
    assert_eq!(identity_calls.get(), 1);
    assert_eq!(no_op.report.route_depth, 1);
    assert!(Arc::ptr_eq(no_op.map.root.as_ref().unwrap(), source_root));
    assert_eq!(no_op.into_unused(), Some((1, 101)));
}

#[test]
fn point_insert_missing_duplicate_and_unchanged_preserve_sources() {
    let empty = OtpHamtMap::new();
    let missing = match insert_u64(&empty, hash(1), 1, 101, InsertPolicy::UpdateExisting) {
        Err(error) => error,
        Ok(_) => panic!("update on an empty map must be missing"),
    };
    assert!(matches!(missing.cause(), OtpHamtError::MissingKey));
    assert_eq!((*missing.key(), *missing.value()), (1, 101));
    let (cause, key, value) = missing.into_parts();
    assert!(matches!(cause, OtpHamtError::MissingKey));
    assert_eq!((key, value), (1, 101));
    assert!(empty.is_empty());

    let map = insert_u64(&empty, hash(1), 1, 101, InsertPolicy::Put)
        .unwrap()
        .map;
    let root = map.root.as_ref().expect("source root").clone();
    let duplicate = match insert_u64(&map, hash(1), 1, 202, InsertPolicy::RejectExisting) {
        Err(error) => error,
        Ok(_) => panic!("reject-existing must return its source"),
    };
    assert!(matches!(duplicate.cause(), OtpHamtError::DuplicateKey));
    assert_eq!(duplicate.into_parts().1, 1);
    assert!(Arc::ptr_eq(map.root.as_ref().unwrap(), &root));

    let unchanged = insert_u64(&map, hash(1), 1, 101, InsertPolicy::Put).unwrap();
    assert!(Arc::ptr_eq(
        map.root.as_ref().unwrap(),
        unchanged.map.root.as_ref().unwrap()
    ));
    assert_eq!(unchanged.into_unused(), Some((1, 101)));
    assert!(Arc::ptr_eq(map.root.as_ref().unwrap(), &root));
    assert_eq!(map.len(), 1);
}

#[test]
fn collision_noop_bypasses_reserve_and_replacement_uses_incoming_pair() {
    let source_drops = Arc::new(AtomicUsize::new(0));
    let mut map = OtpHamtMap::new();
    for identity in 1..=3 {
        map = map
            .insert(
                hash(7),
                tracked(identity, identity, &source_drops),
                tracked(identity + 100, identity + 100, &source_drops),
                InsertPolicy::Put,
                &TrackedSemantics,
                &mut (),
                &TrackedValueIdentity,
            )
            .unwrap()
            .map;
    }
    let source_root = map.root.as_ref().unwrap().clone();
    let source_root_count = Arc::strong_count(&source_root);
    let source_entry_counts = tracked_entry_arc_counts(&map);
    let source_trace = tracked_physical_trace(&map);

    let noop_drops = Arc::new(AtomicUsize::new(0));
    let noop = map
        .insert_with_reserve_fault(
            hash(7),
            tracked(22, 2, &noop_drops),
            tracked(102, 999, &noop_drops),
            InsertPolicy::Put,
            &TrackedSemantics,
            &mut (),
            &TrackedValueIdentity,
            0,
        )
        .expect("unchanged collision value must not reach the armed reserve");
    assert!(!noop.inserted);
    assert!(noop.previous.is_none());
    assert!(Arc::ptr_eq(
        noop.map.root.as_ref().unwrap(),
        map.root.as_ref().unwrap()
    ));
    assert_eq!(tracked_physical_trace(&noop.map), source_trace);
    assert_eq!(tracked_entry_arc_counts(&map), source_entry_counts);
    assert_eq!(Arc::strong_count(&source_root), source_root_count + 1);
    assert_eq!(noop_drops.load(AtomicOrdering::SeqCst), 0);
    let (unused_key, unused_value) = noop.into_unused().unwrap();
    assert_eq!((unused_key.identity, unused_value.identity), (22, 102));
    assert_eq!(noop_drops.load(AtomicOrdering::SeqCst), 0);
    assert_eq!(Arc::strong_count(&source_root), source_root_count);
    drop((unused_key, unused_value));
    assert_eq!(noop_drops.load(AtomicOrdering::SeqCst), 2);

    let replacement_drops = Arc::new(AtomicUsize::new(0));
    let replacement = map
        .insert(
            hash(7),
            tracked(222, 2, &replacement_drops),
            tracked(202, 999, &replacement_drops),
            InsertPolicy::Put,
            &TrackedSemantics,
            &mut (),
            &TrackedValueIdentity,
        )
        .unwrap();
    assert!(!replacement.inserted);
    assert_eq!(replacement.previous.as_ref().unwrap().key().identity, 2);
    assert_eq!(replacement.previous.as_ref().unwrap().value().identity, 102);
    assert_eq!(
        replacement
            .map
            .iter()
            .map(|entry| (entry.key().identity, entry.value().identity))
            .collect::<Vec<_>>(),
        vec![(1, 101), (222, 202), (3, 103)]
    );
    assert_eq!(replacement_drops.load(AtomicOrdering::SeqCst), 0);
    assert_eq!(source_drops.load(AtomicOrdering::SeqCst), 0);
    assert!(Arc::ptr_eq(map.root.as_ref().unwrap(), &source_root));
    assert_eq!(Arc::strong_count(&source_root), source_root_count);
    let retained_counts = tracked_entry_arc_counts(&map);
    assert_eq!(retained_counts.len(), source_entry_counts.len());
    for ((retained_ptr, retained_count), (source_ptr, source_count)) in
        retained_counts.iter().zip(source_entry_counts.iter())
    {
        assert_eq!(retained_ptr, source_ptr);
        assert_eq!(*retained_count, source_count + 1);
    }
    drop(replacement);
    assert_eq!(replacement_drops.load(AtomicOrdering::SeqCst), 2);
    assert_eq!(source_drops.load(AtomicOrdering::SeqCst), 0);
    assert_eq!(tracked_entry_arc_counts(&map), source_entry_counts);
    drop((source_root, map));
    assert_eq!(source_drops.load(AtomicOrdering::SeqCst), 6);
}

#[test]
fn point_remove_missing_paths_bypass_the_armed_reserve() {
    let empty = OtpHamtMap::<u64, u64>::new();
    let missing = empty
        .remove_with_reserve_fault(hash(1), &1, &U64Semantics, &mut (), 0)
        .unwrap();
    assert!(missing.removed.is_none());
    assert!(missing.map.root.is_none());

    let direct = insert_u64(&empty, hash(1), 1, 101, InsertPolicy::Put)
        .unwrap()
        .map;
    let direct_root = direct.root.as_ref().unwrap();
    for (route, key) in [(hash(2), 2), (hash(1), 9)] {
        let missing = direct
            .remove_with_reserve_fault(route, &key, &U64Semantics, &mut (), 0)
            .unwrap();
        assert!(missing.removed.is_none());
        assert!(Arc::ptr_eq(missing.map.root.as_ref().unwrap(), direct_root));
        assert_eq!(physical_trace(&missing.map), physical_trace(&direct));
    }

    let collision = insert_u64(&direct, hash(1), 2, 102, InsertPolicy::Put)
        .unwrap()
        .map;
    let collision_root = collision.root.as_ref().unwrap();
    let missing = collision
        .remove_with_reserve_fault(hash(1), &3, &U64Semantics, &mut (), 0)
        .unwrap();
    assert!(missing.removed.is_none());
    assert!(Arc::ptr_eq(
        missing.map.root.as_ref().unwrap(),
        collision_root
    ));
    assert_eq!(physical_trace(&missing.map), physical_trace(&collision));
}

#[test]
fn point_remove_normalizes_every_leaf_and_internal_shape() {
    let single = insert_u64(&OtpHamtMap::new(), hash(1), 1, 101, InsertPolicy::Put)
        .unwrap()
        .map;
    let removed = single.remove(hash(1), &1, &U64Semantics, &mut ()).unwrap();
    assert_eq!(*removed.removed.unwrap().key(), 1);
    assert!(removed.map.is_empty());
    assert!(removed.map.root.is_none());

    let mut collision = OtpHamtMap::new();
    for key in 1..=3 {
        collision = insert_u64(&collision, hash(7), key, key + 100, InsertPolicy::Put)
            .unwrap()
            .map;
    }
    let shortened = collision
        .remove(hash(7), &2, &U64Semantics, &mut ())
        .unwrap();
    assert_eq!(*shortened.removed.as_ref().unwrap().key(), 2);
    assert_eq!(
        shortened
            .map
            .iter()
            .map(|entry| *entry.key())
            .collect::<Vec<_>>(),
        vec![1, 3]
    );
    let Some(HeadNode::Bitmap(head)) = shortened.map.root.as_deref() else {
        panic!("shortened collision retains its bitmap head");
    };
    let mut child = &head.children[0];
    for _ in 1..LEVELS {
        let Child::Node(node) = child else {
            panic!("collision route must retain its bitmap node");
        };
        child = &node.children[0];
    }
    assert!(matches!(child, Child::Collision(_)));

    let pair = collision
        .remove(hash(7), &3, &U64Semantics, &mut ())
        .unwrap()
        .map;
    let pair = pair.remove(hash(7), &2, &U64Semantics, &mut ()).unwrap();
    let Some(HeadNode::Bitmap(head)) = pair.map.root.as_deref() else {
        panic!("collision pair retains its bitmap head");
    };
    let [Child::Entry(survivor)] = head.children.as_ref() else {
        panic!("two-entry collision must normalize to its survivor");
    };
    assert_eq!(*survivor.key(), 1);

    let mut internal = OtpHamtMap::new();
    for (route, key) in [(hash(0x10), 1), (hash(0x20), 2)] {
        internal = insert_u64(&internal, route, key, key + 100, InsertPolicy::Put)
            .unwrap()
            .map;
    }
    let promoted = internal
        .remove(hash(0x10), &1, &U64Semantics, &mut ())
        .unwrap();
    let Some(HeadNode::Bitmap(head)) = promoted.map.root.as_deref() else {
        panic!("promoted entry retains the bitmap head");
    };
    let [Child::Entry(entry)] = head.children.as_ref() else {
        panic!("a lone internal entry must promote into the head");
    };
    assert_eq!(*entry.key(), 2);

    let mut nested = OtpHamtMap::new();
    for (route, key) in [(hash(0x100), 1), (hash(0x200), 2), (hash(0x10), 3)] {
        nested = insert_u64(&nested, route, key, key + 100, InsertPolicy::Put)
            .unwrap()
            .map;
    }
    let retained = nested
        .remove(hash(0x10), &3, &U64Semantics, &mut ())
        .unwrap();
    let Some(HeadNode::Bitmap(head)) = retained.map.root.as_deref() else {
        panic!("nested route retains the bitmap head");
    };
    let [Child::Node(outer)] = head.children.as_ref() else {
        panic!("a lone internal node must not promote through its parent");
    };
    let [Child::Node(inner)] = outer.children.as_ref() else {
        panic!("the retained parent must contain the deeper node");
    };
    assert_eq!(inner.children.len(), 2);

    let mut array = OtpHamtMap::new();
    for key in 0..FANOUT as u64 {
        array = insert_u64(&array, hash(key), key, key + 100, InsertPolicy::Put)
            .unwrap()
            .map;
    }
    let array = array
        .remove(hash(7), &7, &U64Semantics, &mut ())
        .unwrap()
        .map;
    let Some(HeadNode::Bitmap(head)) = array.root.as_deref() else {
        panic!("a direct array deletion must normalize to a bitmap head");
    };
    assert_eq!(head.bitmap, FULL_BITMAP & !(1_u16 << 7));
    assert_eq!(head.children.len(), FANOUT - 1);
}

#[test]
fn point_remove_collapses_the_deepest_singleton_route_without_reserving() {
    fn singleton_node(child: Child<u64, u64>) -> Child<u64, u64> {
        Child::Node(Arc::new(BitmapNode {
            bitmap: 1,
            children: vec![child].into_boxed_slice(),
        }))
    }

    let first = Arc::new(Entry {
        hash: hash(0),
        key: 1,
        value: 101,
    });
    let second = Arc::new(Entry {
        hash: hash(0),
        key: 2,
        value: 102,
    });
    let mut child = Child::Collision(Arc::new(CollisionNode {
        hash: hash(0),
        entries: test_collision_sequence(vec![first, second]),
    }));
    for _ in 1..LEVELS {
        child = singleton_node(child);
    }
    let map = OtpHamtMap {
        root: Some(Arc::new(HeadNode::Bitmap(BitmapNode {
            bitmap: 1,
            children: vec![child].into_boxed_slice(),
        }))),
        len: 2,
    };
    let error = match map.remove_with_reserve_fault(hash(0), &2, &U64Semantics, &mut (), 0) {
        Err(error) => error,
        Ok(_) => panic!("the deep cascade still reserves its final head path"),
    };
    assert!(matches!(
        error,
        OtpHamtError::Storage("point-remove head path")
    ));
    let removed = map
        .remove_with_reserve_fault(hash(0), &2, &U64Semantics, &mut (), 1)
        .expect("deep promotion uses only the final head-path reserve");
    assert_eq!(*removed.removed.as_ref().unwrap().key(), 2);
    let Some(HeadNode::Bitmap(head)) = removed.map.root.as_deref() else {
        panic!("deep survivor retains a bitmap head");
    };
    let [Child::Entry(entry)] = head.children.as_ref() else {
        panic!("collision survivor must promote through every singleton node");
    };
    assert_eq!(*entry.key(), 1);

    let leaf = Arc::new(Entry {
        hash: hash(0),
        key: 3,
        value: 103,
    });
    let mut child = Child::Entry(leaf);
    for _ in 1..LEVELS {
        child = singleton_node(child);
    }
    let map = OtpHamtMap {
        root: Some(Arc::new(HeadNode::Bitmap(BitmapNode {
            bitmap: 1,
            children: vec![child].into_boxed_slice(),
        }))),
        len: 1,
    };
    let removed = map
        .remove_with_reserve_fault(hash(0), &3, &U64Semantics, &mut (), 0)
        .expect("singleton InternalDrop cascade must not reserve");
    assert_eq!(*removed.removed.as_ref().unwrap().key(), 3);
    assert!(removed.map.root.is_none());
    assert!(removed.map.is_empty());
}

#[test]
fn point_remove_rejects_duplicate_strict_collision_keys_before_reserve() {
    let first = Arc::new(Entry {
        hash: hash(7),
        key: 1,
        value: 101,
    });
    let second = Arc::new(Entry {
        hash: hash(7),
        key: 1,
        value: 102,
    });
    let map = OtpHamtMap {
        root: Some(Arc::new(HeadNode::Bitmap(BitmapNode {
            bitmap: route_bit(hash(7), 0),
            children: vec![Child::Collision(Arc::new(CollisionNode {
                hash: hash(7),
                entries: test_collision_sequence(vec![first, second]),
            }))]
            .into_boxed_slice(),
        }))),
        len: 2,
    };
    let root = map.root.as_ref().unwrap().clone();
    let error = match map.remove_with_reserve_fault(hash(7), &1, &U64Semantics, &mut (), 0) {
        Err(error) => error,
        Ok(_) => panic!("duplicate strict collision keys must be rejected"),
    };
    assert!(matches!(
        error,
        OtpHamtError::Invariant("collision node contains duplicate strict keys")
    ));
    assert!(Arc::ptr_eq(map.root.as_ref().unwrap(), &root));
    assert_eq!(map.len(), 2);
}

#[test]
fn every_point_remove_reserve_fault_preserves_source_arcs_and_owners() {
    fn build(
        rows: &[(MapKeyHash64, u64)],
    ) -> (OtpHamtMap<TrackedOwner, TrackedOwner>, Arc<AtomicUsize>) {
        let drops = Arc::new(AtomicUsize::new(0));
        let mut map = OtpHamtMap::new();
        for (identity, (route, semantic)) in rows.iter().enumerate() {
            let identity = identity as u64 + 1;
            map = map
                .insert(
                    *route,
                    tracked(identity, *semantic, &drops),
                    tracked(identity + 100, identity + 100, &drops),
                    InsertPolicy::Put,
                    &TrackedSemantics,
                    &mut (),
                    &TrackedValueIdentity,
                )
                .unwrap()
                .map;
        }
        (map, drops)
    }

    fn assert_faults(
        map: OtpHamtMap<TrackedOwner, TrackedOwner>,
        source_drops: Arc<AtomicUsize>,
        route: MapKeyHash64,
        semantic: u64,
        expected_stages: &[&'static str],
    ) {
        let root = map.root.as_ref().unwrap().clone();
        let root_count = Arc::strong_count(&root);
        let entry_counts = tracked_entry_arc_counts(&map);
        for (ordinal, expected_stage) in expected_stages.iter().enumerate() {
            let query_drops = Arc::new(AtomicUsize::new(0));
            let query = tracked(10_000 + ordinal as u64, semantic, &query_drops);
            let error = match map.remove_with_reserve_fault(
                route,
                &query,
                &TrackedSemantics,
                &mut (),
                ordinal,
            ) {
                Err(error) => error,
                Ok(_) => panic!("selected point-remove reserve must fail"),
            };
            assert!(matches!(
                error,
                OtpHamtError::Storage(stage) if stage == *expected_stage
            ));
            assert_eq!(query_drops.load(AtomicOrdering::SeqCst), 0);
            assert!(Arc::ptr_eq(map.root.as_ref().unwrap(), &root));
            assert_eq!(Arc::strong_count(&root), root_count);
            assert_eq!(tracked_entry_arc_counts(&map), entry_counts);
            assert_eq!(source_drops.load(AtomicOrdering::SeqCst), 0);
            drop(query);
            assert_eq!(query_drops.load(AtomicOrdering::SeqCst), 1);
        }
        let query_drops = Arc::new(AtomicUsize::new(0));
        let query = tracked(20_000, semantic, &query_drops);
        let removed = map
            .remove_with_reserve_fault(
                route,
                &query,
                &TrackedSemantics,
                &mut (),
                expected_stages.len(),
            )
            .expect("the first ordinal after every reserve seam must succeed");
        assert!(removed.removed.is_some());
        assert_eq!(removed.map.len(), map.len() - 1);
        assert_eq!(source_drops.load(AtomicOrdering::SeqCst), 0);
        drop(removed);
        assert_eq!(tracked_entry_arc_counts(&map), entry_counts);
        assert_eq!(Arc::strong_count(&root), root_count);
        drop(query);
        assert_eq!(query_drops.load(AtomicOrdering::SeqCst), 1);
        let owner_count = map.len() * 2;
        drop((root, map));
        assert_eq!(source_drops.load(AtomicOrdering::SeqCst), owner_count);
    }

    let (head, drops) = build(&[(hash(1), 1), (hash(2), 2)]);
    assert_faults(head, drops, hash(1), 1, &["point-remove head bitmap"]);

    let (collision_pair, drops) = build(&[(hash(7), 1), (hash(7), 2)]);
    assert_faults(
        collision_pair,
        drops,
        hash(7),
        2,
        &["point-remove head path"],
    );

    let (collision, drops) = build(&[(hash(7), 1), (hash(7), 2), (hash(7), 3)]);
    let mut collision_stages = vec!["collision sequence removal leaf"];
    collision_stages.extend(core::iter::repeat_n("point-remove bitmap path", LEVELS - 1));
    collision_stages.push("point-remove head path");
    assert_faults(collision, drops, hash(7), 2, &collision_stages);

    let (internal, drops) = build(&[(hash(0x10), 1), (hash(0x20), 2)]);
    assert_faults(internal, drops, hash(0x10), 1, &["point-remove head path"]);

    let (wrapped_collision, drops) =
        build(&[(hash(0), 1), (hash(0), 2), (hash(0), 3), (hash(0x10), 4)]);
    let mut wrapped_stages = vec!["collision sequence removal leaf"];
    wrapped_stages.extend(core::iter::repeat_n("point-remove bitmap path", LEVELS - 1));
    wrapped_stages.push("point-remove head path");
    assert_faults(wrapped_collision, drops, hash(0), 2, &wrapped_stages);

    let (lone_collision, drops) = build(&[(hash(0), 1), (hash(0), 2), (hash(0x10), 3)]);
    assert_faults(
        lone_collision,
        drops,
        hash(0x10),
        3,
        &["point-remove bitmap", "point-remove head path"],
    );

    let array_rows = (0..FANOUT as u64)
        .map(|route| (hash(route), route))
        .collect::<Vec<_>>();
    let (array, drops) = build(&array_rows);
    assert_faults(array, drops, hash(7), 7, &["point-remove array head"]);

    let mut array_collision_rows = vec![(hash(0), 100), (hash(0), 101), (hash(0), 102)];
    array_collision_rows.extend((1..FANOUT as u64).map(|route| (hash(route), route)));
    let (array_collision, drops) = build(&array_collision_rows);
    let mut array_collision_stages = vec!["collision sequence removal leaf"];
    array_collision_stages.extend(core::iter::repeat_n("point-remove bitmap path", LEVELS - 1));
    array_collision_stages.push("point-remove array path");
    assert_faults(
        array_collision,
        drops,
        hash(0),
        101,
        &array_collision_stages,
    );
}

#[test]
fn point_remove_finishes_semantics_before_reserve_and_commit() {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum SemanticFailure {
        Armed,
    }

    impl fmt::Display for SemanticFailure {
        fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("armed point-remove semantic failure")
        }
    }

    struct Semantics {
        calls: std::cell::Cell<usize>,
        fail_at: std::cell::Cell<Option<usize>>,
        armed: std::cell::Cell<bool>,
    }

    impl KeySemantics<u64> for Semantics {
        type Error = SemanticFailure;
        type Workspace = ();

        fn strict_eq(
            &self,
            left: &u64,
            right: &u64,
            _workspace: &mut Self::Workspace,
        ) -> Result<bool, Self::Error> {
            assert!(!self.armed.get(), "strict equality ran during commit");
            let call = self.calls.get();
            self.calls.set(call + 1);
            if self.fail_at.get() == Some(call) {
                return Err(SemanticFailure::Armed);
            }
            Ok(left == right)
        }

        fn compare(
            &self,
            _left: &u64,
            _right: &u64,
            _workspace: &mut Self::Workspace,
        ) -> Result<Ordering, Self::Error> {
            panic!("point remove must not call comparator ordering")
        }
    }

    let mut map = OtpHamtMap::new();
    for key in 1..=3 {
        map = insert_u64(&map, hash(7), key, key + 100, InsertPolicy::Put)
            .unwrap()
            .map;
    }
    let source_root = map.root.as_ref().unwrap();
    let source_trace = physical_trace(&map);
    let semantics = Semantics {
        calls: std::cell::Cell::new(0),
        fail_at: std::cell::Cell::new(Some(2)),
        armed: std::cell::Cell::new(false),
    };
    let error = match map.remove_with_reserve_fault(hash(7), &2, &semantics, &mut (), 0) {
        Err(error) => error,
        Ok(_) => panic!("late semantic failure must precede the armed reserve"),
    };
    assert!(matches!(
        error,
        OtpHamtError::Semantic(SemanticFailure::Armed)
    ));
    assert_eq!(semantics.calls.get(), 3);
    assert!(Arc::ptr_eq(map.root.as_ref().unwrap(), source_root));
    assert_eq!(physical_trace(&map), source_trace);

    semantics.calls.set(0);
    semantics.fail_at.set(None);
    let mut control = RemovePrepareControl::default();
    let preparation = prepare_point_remove(&map, hash(7), &2, &semantics, &mut (), &mut control)
        .expect("valid collision removal must prepare");
    assert_eq!(semantics.calls.get(), 3);
    let PointRemovePreparation::Found(found) = preparation else {
        panic!("existing collision key must prepare a removal");
    };
    let calls_before_commit = semantics.calls.get();
    semantics.armed.set(true);
    let removed = found.commit();
    assert_eq!(semantics.calls.get(), calls_before_commit);
    assert_eq!(*removed.removed.as_ref().unwrap().key(), 2);
    assert_eq!(
        removed
            .map
            .iter()
            .map(|entry| *entry.key())
            .collect::<Vec<_>>(),
        vec![1, 3]
    );
}

#[test]
fn point_remove_returns_the_exact_stored_owner_and_retires_once() {
    let drops = Arc::new(AtomicUsize::new(0));
    let mut map = OtpHamtMap::new();
    for identity in 1..=3 {
        map = map
            .insert(
                hash(7),
                tracked(identity, identity, &drops),
                tracked(identity + 100, identity + 100, &drops),
                InsertPolicy::Put,
                &TrackedSemantics,
                &mut (),
                &TrackedValueIdentity,
            )
            .unwrap()
            .map;
    }
    let query_drops = Arc::new(AtomicUsize::new(0));
    let query = tracked(20, 2, &query_drops);
    let source_entry = map
        .get(hash(7), &query, &TrackedSemantics, &mut ())
        .unwrap()
        .entry
        .expect("source middle entry");
    let source_entry_count = Arc::strong_count(&source_entry);
    let source_counts = tracked_entry_arc_counts(&map);
    let removal = map
        .remove(hash(7), &query, &TrackedSemantics, &mut ())
        .unwrap();
    let removed = removal.removed.unwrap();
    let retained_map = removal.map;
    assert!(Arc::ptr_eq(&removed, &source_entry));
    assert_eq!(Arc::strong_count(&source_entry), source_entry_count + 1);
    assert_eq!((removed.key().identity, removed.value().identity), (2, 102));
    let retained_counts = tracked_entry_arc_counts(&map);
    for ((retained_ptr, retained_count), (source_ptr, source_count)) in
        retained_counts.iter().zip(source_counts.iter())
    {
        assert_eq!(retained_ptr, source_ptr);
        assert_eq!(*retained_count, source_count + 1);
    }
    assert_eq!(drops.load(AtomicOrdering::SeqCst), 0);
    drop(map);
    assert_eq!(drops.load(AtomicOrdering::SeqCst), 0);
    drop(removed);
    assert_eq!(Arc::strong_count(&source_entry), 1);
    assert_eq!(drops.load(AtomicOrdering::SeqCst), 0);
    drop(source_entry);
    assert_eq!(drops.load(AtomicOrdering::SeqCst), 2);
    drop(retained_map);
    assert_eq!(drops.load(AtomicOrdering::SeqCst), 6);
    assert_eq!(query_drops.load(AtomicOrdering::SeqCst), 0);
    drop(query);
    assert_eq!(query_drops.load(AtomicOrdering::SeqCst), 1);
}

#[test]
fn bulk_empty_is_inert_and_nibble_reversal_matches_point_builds() {
    struct PanicSemantics;
    impl KeySemantics<u64> for PanicSemantics {
        type Error = Infallible;
        type Workspace = ();

        fn strict_eq(
            &self,
            _left: &u64,
            _right: &u64,
            _workspace: &mut Self::Workspace,
        ) -> Result<bool, Self::Error> {
            panic!("empty bulk build must not call strict equality")
        }

        fn compare(
            &self,
            _left: &u64,
            _right: &u64,
            _workspace: &mut Self::Workspace,
        ) -> Result<Ordering, Self::Error> {
            panic!("empty bulk build must not call HAMT comparison")
        }
    }
    impl BulkKeySemantics<u64> for PanicSemantics {
        fn strict_total_compare(
            &self,
            _left: &u64,
            _right: &u64,
            _workspace: &mut Self::Workspace,
        ) -> Result<Ordering, Self::Error> {
            panic!("empty bulk build must not call strict total order")
        }
    }

    let mut control = BulkPrepareControl::fail_reserve(0);
    let empty = bulk_ok(OtpHamtMap::<u64, u64>::build_preplanned_with_control(
        Vec::new(),
        &PanicSemantics,
        &mut (),
        &mut control,
    ));
    assert!(empty.is_empty());
    assert_eq!(control.next_reserve, 0);
    assert_eq!(control.commit_visits, 0);
    let error = match OtpHamtMap::build_preplanned_with_control(
        bulk_rows(&[(1, 1)]),
        &BulkU64Semantics {
            comparator_equal: false,
        },
        &mut BulkU64Workspace::default(),
        &mut control,
    ) {
        Err(error) => error,
        Ok(_) => panic!("empty build must leave reserve ordinal zero armed"),
    };
    assert!(matches!(
        error.cause(),
        OtpHamtError::Storage("bulk strict index workspace")
    ));

    let rows = [(0x01, 1), (0x10, 2), (0x100, 3), (0x11, 4), (0x21, 5)];
    let mut workspace = BulkU64Workspace::default();
    let bulk = bulk_ok(OtpHamtMap::build_preplanned(
        bulk_rows(&rows),
        &BulkU64Semantics {
            comparator_equal: false,
        },
        &mut workspace,
    ));
    let point = sequential_rows(&rows);
    assert_eq!(physical_trace(&bulk), physical_trace(&point));
    assert_eq!(
        bulk.iter().map(|entry| *entry.key()).collect::<Vec<_>>(),
        vec![3, 2, 1, 4, 5]
    );
    assert!(nibble_reversed_route(hash(0x10)) < nibble_reversed_route(hash(0x01)));
    assert!(nibble_reversed_route(hash(0x100)) < nibble_reversed_route(hash(0x10)));

    let mut array_rows = [(0_u64, 0_u64); FANOUT];
    for (route, row) in array_rows.iter_mut().enumerate() {
        *row = (route as u64, route as u64);
    }
    let mut workspace = BulkU64Workspace::default();
    let array = bulk_ok(OtpHamtMap::build_preplanned(
        bulk_rows(&array_rows),
        &BulkU64Semantics {
            comparator_equal: false,
        },
        &mut workspace,
    ));
    assert_eq!(
        physical_trace(&array),
        physical_trace(&sequential_rows(&array_rows))
    );
    assert!(array.head_is_array());

    for rows in [
        vec![(0xabc, 1)],
        vec![(0, 1), (1_u64 << 60, 2)],
        vec![(1_u64 << 60, 2), (0, 1)],
    ] {
        let mut workspace = BulkU64Workspace::default();
        let bulk = bulk_ok(OtpHamtMap::build_preplanned(
            bulk_rows(&rows),
            &BulkU64Semantics {
                comparator_equal: false,
            },
            &mut workspace,
        ));
        assert_eq!(
            physical_trace(&bulk),
            physical_trace(&sequential_rows(&rows))
        );
    }
}

#[test]
fn bulk_collision_preserves_caller_order_and_commit_has_no_callbacks() {
    let rows = [(7, 3), (7, 1), (7, 2)];
    let mut workspace = BulkU64Workspace::default();
    let mut control = BulkPrepareControl::default();
    let prepared = prepare_bulk_build(
        &bulk_rows(&rows),
        &BulkU64Semantics {
            comparator_equal: true,
        },
        &mut workspace,
        &mut control,
    )
    .unwrap();
    assert_eq!(workspace.compare_calls, 4);
    assert_eq!(
        prepared
            .plans
            .iter()
            .filter(|plan| matches!(plan, BulkPlanNode::Collision { .. }))
            .count(),
        1
    );
    let callback_counts = (
        workspace.strict_total_calls,
        workspace.strict_eq_calls,
        workspace.compare_calls,
    );
    workspace.armed = true;
    let map = prepared.commit(bulk_rows(&rows), &mut control);
    assert_eq!(
        (
            workspace.strict_total_calls,
            workspace.strict_eq_calls,
            workspace.compare_calls,
        ),
        callback_counts
    );
    assert_eq!(
        map.iter().map(|entry| *entry.key()).collect::<Vec<_>>(),
        vec![3, 1, 2]
    );
    struct EqualSemantics;
    impl KeySemantics<u64> for EqualSemantics {
        type Error = Infallible;
        type Workspace = ();

        fn strict_eq(
            &self,
            left: &u64,
            right: &u64,
            _workspace: &mut Self::Workspace,
        ) -> Result<bool, Self::Error> {
            Ok(left == right)
        }

        fn compare(
            &self,
            _left: &u64,
            _right: &u64,
            _workspace: &mut Self::Workspace,
        ) -> Result<Ordering, Self::Error> {
            Ok(Ordering::Equal)
        }
    }
    let mut point = OtpHamtMap::new();
    for (route, key) in rows {
        point = point
            .insert(
                hash(route),
                key,
                key + 100,
                InsertPolicy::Put,
                &EqualSemantics,
                &mut (),
                &U64ValueIdentity,
            )
            .unwrap()
            .map;
    }
    assert_eq!(physical_trace(&map), physical_trace(&point));
}

#[test]
fn bulk_validation_failures_return_the_exact_source_vector() {
    fn assert_source(
        error: OtpHamtBulkError<u64, u64, &'static str>,
        expected: &[(u64, u64)],
        pointer: *const PreplannedRow<u64, u64>,
        capacity: usize,
    ) -> OtpHamtError<&'static str> {
        assert_eq!(error.rows().as_ptr(), pointer);
        assert_eq!(error.row_capacity(), capacity);
        assert_eq!(
            error
                .rows()
                .iter()
                .map(|row| (row.hash().get(), *row.key()))
                .collect::<Vec<_>>(),
            expected
        );
        error.into_parts().0
    }

    let mut duplicate = bulk_rows(&[(1, 1), (2, 1)]);
    duplicate.shrink_to_fit();
    let pointer = duplicate.as_ptr();
    let capacity = duplicate.capacity();
    let cause = assert_source(
        bulk_error(OtpHamtMap::build_preplanned(
            duplicate,
            &BulkU64Semantics {
                comparator_equal: false,
            },
            &mut BulkU64Workspace::default(),
        )),
        &[(1, 1), (2, 1)],
        pointer,
        capacity,
    );
    assert!(matches!(
        cause,
        OtpHamtError::SemanticContract("strict-equal keys have different preplanned hashes")
    ));

    let mut unordered = bulk_rows(&[(7, 2), (7, 1)]);
    unordered.shrink_to_fit();
    let pointer = unordered.as_ptr();
    let capacity = unordered.capacity();
    let cause = assert_source(
        bulk_error(OtpHamtMap::build_preplanned(
            unordered,
            &BulkU64Semantics {
                comparator_equal: false,
            },
            &mut BulkU64Workspace::default(),
        )),
        &[(7, 2), (7, 1)],
        pointer,
        capacity,
    );
    assert!(matches!(cause, OtpHamtError::SemanticContract(_)));

    let mut semantic = bulk_rows(&[(7, 1), (7, 2), (7, 3)]);
    semantic.shrink_to_fit();
    let pointer = semantic.as_ptr();
    let capacity = semantic.capacity();
    let mut workspace = BulkU64Workspace {
        fail_compare_at: Some(3),
        ..BulkU64Workspace::default()
    };
    let cause = assert_source(
        bulk_error(OtpHamtMap::build_preplanned(
            semantic,
            &BulkU64Semantics {
                comparator_equal: true,
            },
            &mut workspace,
        )),
        &[(7, 1), (7, 2), (7, 3)],
        pointer,
        capacity,
    );
    assert!(matches!(
        cause,
        OtpHamtError::Semantic("armed bulk comparison failure")
    ));
}

#[test]
fn every_bulk_reserve_fault_returns_exact_tracked_rows() {
    fn make_rows(drops: &Arc<AtomicUsize>) -> Vec<PreplannedRow<TrackedOwner, TrackedOwner>> {
        [(0x10, 1), (0x20, 2), (0x20, 3)]
            .into_iter()
            .map(|(route, identity)| {
                PreplannedRow::new(
                    hash(route),
                    tracked(identity, identity, drops),
                    tracked(identity + 100, identity + 100, drops),
                )
            })
            .collect()
    }

    struct Semantics;
    impl KeySemantics<TrackedOwner> for Semantics {
        type Error = Infallible;
        type Workspace = ();

        fn strict_eq(
            &self,
            left: &TrackedOwner,
            right: &TrackedOwner,
            _workspace: &mut Self::Workspace,
        ) -> Result<bool, Self::Error> {
            Ok(left.identity == right.identity)
        }

        fn compare(
            &self,
            left: &TrackedOwner,
            right: &TrackedOwner,
            _workspace: &mut Self::Workspace,
        ) -> Result<Ordering, Self::Error> {
            Ok(left.identity.cmp(&right.identity))
        }
    }
    impl BulkKeySemantics<TrackedOwner> for Semantics {
        fn strict_total_compare(
            &self,
            left: &TrackedOwner,
            right: &TrackedOwner,
            _workspace: &mut Self::Workspace,
        ) -> Result<Ordering, Self::Error> {
            Ok(left.identity.cmp(&right.identity))
        }
    }

    let mut fault_count = 0;
    let mut fault_stages = Vec::new();
    for ordinal in 0..32 {
        let drops = Arc::new(AtomicUsize::new(0));
        let mut rows = make_rows(&drops);
        rows.shrink_to_fit();
        let pointer = rows.as_ptr();
        let capacity = rows.capacity();
        match OtpHamtMap::build_preplanned_with_reserve_fault(rows, &Semantics, &mut (), ordinal) {
            Err(error) => {
                fault_count += 1;
                let OtpHamtError::Storage(stage) = error.cause() else {
                    panic!("bulk reserve fault must return Storage");
                };
                fault_stages.push(*stage);
                assert_eq!(error.rows().as_ptr(), pointer);
                assert_eq!(error.row_capacity(), capacity);
                assert_eq!(drops.load(AtomicOrdering::SeqCst), 0);
                let (_, rows) = error.into_parts();
                assert_eq!(
                    rows.iter()
                        .map(|row| row.key().identity)
                        .collect::<Vec<_>>(),
                    vec![1, 2, 3]
                );
                drop(rows);
                assert_eq!(drops.load(AtomicOrdering::SeqCst), 6);
            }
            Ok(map) => {
                assert_eq!(map.len(), 3);
                drop(map);
                assert_eq!(drops.load(AtomicOrdering::SeqCst), 6);
                break;
            }
        }
    }
    assert_eq!(fault_count, fault_stages.len());
    let mut expected_stages = vec![
        "bulk strict index workspace",
        "bulk merge scratch",
        "bulk plan nodes",
        "bulk collision entries",
        "bulk collision leaf groups",
        "bulk collision leaf entries",
        "bulk collision leaf nodes",
        "bulk collision branch levels",
    ];
    expected_stages.extend(core::iter::repeat_n("bulk bitmap children", LEVELS - 1));
    expected_stages.extend([
        "bulk head children",
        "bulk entry slots",
        "bulk assembly slots",
    ]);
    assert_eq!(fault_stages, expected_stages);
}

#[test]
fn bulk_tracked_semantic_and_contract_failures_preserve_every_owner() {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Failure {
        Armed,
    }

    struct Workspace {
        fail_compare_at: Option<usize>,
        compare_calls: usize,
    }

    struct Semantics;
    impl KeySemantics<TrackedOwner> for Semantics {
        type Error = Failure;
        type Workspace = Workspace;

        fn strict_eq(
            &self,
            left: &TrackedOwner,
            right: &TrackedOwner,
            _workspace: &mut Self::Workspace,
        ) -> Result<bool, Self::Error> {
            Ok(left.identity == right.identity)
        }

        fn compare(
            &self,
            left: &TrackedOwner,
            right: &TrackedOwner,
            workspace: &mut Self::Workspace,
        ) -> Result<Ordering, Self::Error> {
            let call = workspace.compare_calls;
            workspace.compare_calls += 1;
            if workspace.fail_compare_at == Some(call) {
                return Err(Failure::Armed);
            }
            Ok(left.semantic.cmp(&right.semantic))
        }
    }
    impl BulkKeySemantics<TrackedOwner> for Semantics {
        fn strict_total_compare(
            &self,
            left: &TrackedOwner,
            right: &TrackedOwner,
            _workspace: &mut Self::Workspace,
        ) -> Result<Ordering, Self::Error> {
            Ok(left.identity.cmp(&right.identity))
        }
    }

    fn rows(
        drops: &Arc<AtomicUsize>,
        semantics: [u64; 3],
    ) -> Vec<PreplannedRow<TrackedOwner, TrackedOwner>> {
        semantics
            .into_iter()
            .enumerate()
            .map(|(offset, semantic)| {
                let identity = offset as u64 + 1;
                PreplannedRow::new(
                    hash(7),
                    tracked(identity, semantic, drops),
                    tracked(identity + 100, identity + 100, drops),
                )
            })
            .collect()
    }

    for (semantics, fail_compare_at, expected) in [
        ([1, 2, 3], Some(2), "semantic"),
        ([2, 1, 3], None, "contract"),
    ] {
        let drops = Arc::new(AtomicUsize::new(0));
        let mut source = rows(&drops, semantics);
        source.shrink_to_fit();
        let pointer = source.as_ptr();
        let capacity = source.capacity();
        let error = bulk_error(OtpHamtMap::build_preplanned(
            source,
            &Semantics,
            &mut Workspace {
                fail_compare_at,
                compare_calls: 0,
            },
        ));
        assert_eq!(error.rows().as_ptr(), pointer);
        assert_eq!(error.row_capacity(), capacity);
        assert_eq!(drops.load(AtomicOrdering::SeqCst), 0);
        assert_eq!(
            error
                .rows()
                .iter()
                .map(|row| (row.key().identity, row.key().semantic, row.value().identity))
                .collect::<Vec<_>>(),
            vec![
                (1, semantics[0], 101),
                (2, semantics[1], 102),
                (3, semantics[2], 103),
            ]
        );
        match (expected, error.cause()) {
            ("semantic", OtpHamtError::Semantic(Failure::Armed)) => {}
            ("contract", OtpHamtError::SemanticContract(_)) => {}
            _ => panic!("unexpected tracked bulk failure kind"),
        }
        let (_, source) = error.into_parts();
        assert_eq!(drops.load(AtomicOrdering::SeqCst), 0);
        drop(source);
        assert_eq!(drops.load(AtomicOrdering::SeqCst), 6);
    }
}

#[test]
fn bulk_same_hash_work_is_bounded_and_physically_stable() {
    const COUNT: usize = 100_000;
    let rows = (0..COUNT)
        .rev()
        .map(|key| PreplannedRow::new(hash(7), key as u64, key as u64 + 1))
        .collect::<Vec<_>>();
    let mut workspace = BulkU64Workspace::default();
    let mut control = BulkPrepareControl::default();
    let prepared = prepare_bulk_build(
        &rows,
        &BulkU64Semantics {
            comparator_equal: true,
        },
        &mut workspace,
        &mut control,
    )
    .unwrap();
    let log_bound = usize::BITS as usize - (COUNT - 1).leading_zeros() as usize;
    assert!(control.strict_sort_comparisons <= COUNT * log_bound);
    assert!(control.route_sort_comparisons <= COUNT * log_bound);
    assert_eq!(control.strict_validation_visits, COUNT - 1);
    assert_eq!(control.hamt_validation_visits, COUNT - 1);
    assert_eq!(control.topology_visits, COUNT * (LEVELS + 1));
    assert_eq!(control.topology_emission_visits, COUNT * (LEVELS + 1));
    assert_eq!(
        prepared
            .plans
            .iter()
            .filter(|plan| matches!(plan, BulkPlanNode::Collision { .. }))
            .count(),
        1
    );
    let map = prepared.commit(rows, &mut control);
    assert_eq!(control.commit_visits, COUNT + LEVELS + 1);
    assert_eq!(map.len(), COUNT);
    assert_eq!(*map.iter().next().unwrap().key(), (COUNT - 1) as u64);
    assert_eq!(
        *map.iter().nth(COUNT / 2).unwrap().key(),
        (COUNT - 1 - COUNT / 2) as u64
    );
    assert_eq!(*map.iter_rev().next().unwrap().key(), 0);
    for key in [0, COUNT / 2, COUNT - 1] {
        assert_eq!(
            map.get(hash(7), &(key as u64), &U64Semantics, &mut ())
                .unwrap()
                .entry
                .map(|entry| *entry.value()),
            Some(key as u64 + 1)
        );
    }
}

#[test]
fn every_point_insert_reserve_fault_preserves_source_root_and_inputs() {
    fn assert_faults(
        map: &OtpHamtMap<TrackedOwner, TrackedOwner>,
        route: MapKeyHash64,
        semantic: u64,
        policy: InsertPolicy,
        expected_stages: &[&'static str],
    ) {
        let source_root = map.root.as_ref().map(Arc::clone);
        let source_root_count = source_root.as_ref().map(Arc::strong_count);
        let source_entry_counts = tracked_entry_arc_counts(map);
        let assert_source_entries = || {
            assert_eq!(tracked_entry_arc_counts(map), source_entry_counts);
        };
        for (ordinal, expected_stage) in expected_stages.iter().enumerate() {
            let input_drops = Arc::new(AtomicUsize::new(0));
            let error = match map.insert_with_reserve_fault(
                route,
                tracked(10_000 + ordinal as u64, semantic, &input_drops),
                tracked(20_000 + ordinal as u64, semantic, &input_drops),
                policy,
                &TrackedSemantics,
                &mut (),
                &TrackedValueIdentity,
                ordinal,
            ) {
                Err(error) => error,
                Ok(_) => panic!("reserve ordinal {ordinal} must fail"),
            };
            assert_eq!(input_drops.load(AtomicOrdering::SeqCst), 0);
            assert!(
                matches!(
                    error.cause(),
                    OtpHamtError::Storage(stage) if stage == expected_stage
                ),
                "point insert route {route:?}, key {semantic}, reserve ordinal {ordinal}: expected {expected_stage}, got {:?}",
                error.cause()
            );
            let (_, key, value) = error.into_parts();
            assert_eq!(key.identity, 10_000 + ordinal as u64);
            assert_eq!(value.identity, 20_000 + ordinal as u64);
            assert_eq!(input_drops.load(AtomicOrdering::SeqCst), 0);
            drop((key, value));
            assert_eq!(input_drops.load(AtomicOrdering::SeqCst), 2);
            match (&source_root, map.root.as_ref()) {
                (Some(expected), Some(actual)) => {
                    assert!(Arc::ptr_eq(expected, actual));
                    assert_eq!(Arc::strong_count(expected), source_root_count.unwrap());
                }
                (None, None) => {}
                _ => panic!("reserve failure changed source root presence"),
            }
            assert_source_entries();
        }

        let input_drops = Arc::new(AtomicUsize::new(0));
        let mutation = map
            .insert_with_reserve_fault(
                route,
                tracked(30_000, semantic, &input_drops),
                tracked(40_000, semantic, &input_drops),
                policy,
                &TrackedSemantics,
                &mut (),
                &TrackedValueIdentity,
                expected_stages.len(),
            )
            .expect("the first ordinal after every reserve seam must succeed");
        assert_eq!(input_drops.load(AtomicOrdering::SeqCst), 0);
        drop(mutation);
        assert_eq!(input_drops.load(AtomicOrdering::SeqCst), 2);
        if let Some(source_root) = source_root {
            assert!(Arc::ptr_eq(map.root.as_ref().unwrap(), &source_root));
            assert_eq!(Arc::strong_count(&source_root), source_root_count.unwrap());
        } else {
            assert!(map.root.is_none());
        }
        assert_source_entries();
    }

    let source_drops = Arc::new(AtomicUsize::new(0));
    let empty = OtpHamtMap::new();
    assert_faults(
        &empty,
        hash(1),
        1,
        InsertPolicy::Put,
        &["point-insert first head"],
    );

    let head_bitmap = OtpHamtMap::new()
        .insert(
            hash(1),
            tracked(1, 1, &source_drops),
            tracked(101, 101, &source_drops),
            InsertPolicy::Put,
            &TrackedSemantics,
            &mut (),
            &TrackedValueIdentity,
        )
        .unwrap()
        .map;
    assert_faults(
        &head_bitmap,
        hash(2),
        2,
        InsertPolicy::Put,
        &["point-insert head insertion"],
    );
    assert_faults(
        &head_bitmap,
        hash(1),
        1,
        InsertPolicy::Put,
        &["point-insert head path"],
    );
    let mut first_collision_stages = vec![
        "collision sequence leaf level",
        "collision sequence leaf entries",
    ];
    first_collision_stages.extend(core::iter::repeat_n(
        "point-insert collision route",
        LEVELS - 1,
    ));
    first_collision_stages.push("point-insert head path");
    assert_faults(
        &head_bitmap,
        hash(1),
        2,
        InsertPolicy::Put,
        &first_collision_stages,
    );

    let collision = head_bitmap
        .insert(
            hash(1),
            tracked(2, 2, &source_drops),
            tracked(102, 102, &source_drops),
            InsertPolicy::Put,
            &TrackedSemantics,
            &mut (),
            &TrackedValueIdentity,
        )
        .unwrap()
        .map;
    let mut collision_insert_stages = vec!["collision sequence insertion leaf"];
    collision_insert_stages.extend(core::iter::repeat_n("point-insert bitmap path", LEVELS - 1));
    collision_insert_stages.push("point-insert head path");
    assert_faults(
        &collision,
        hash(1),
        3,
        InsertPolicy::Put,
        &collision_insert_stages,
    );
    let mut collision_replace_stages = vec!["collision sequence replacement leaf"];
    collision_replace_stages.extend(core::iter::repeat_n("point-insert bitmap path", LEVELS - 1));
    collision_replace_stages.push("point-insert head path");
    assert_faults(
        &collision,
        hash(1),
        2,
        InsertPolicy::Put,
        &collision_replace_stages,
    );

    let internal = head_bitmap
        .insert(
            hash(0x11),
            tracked(3, 3, &source_drops),
            tracked(103, 103, &source_drops),
            InsertPolicy::Put,
            &TrackedSemantics,
            &mut (),
            &TrackedValueIdentity,
        )
        .unwrap()
        .map;
    assert_faults(
        &internal,
        hash(0x21),
        4,
        InsertPolicy::Put,
        &["point-insert bitmap insertion", "point-insert head path"],
    );

    let mut array = OtpHamtMap::new();
    for route in 0..FANOUT as u64 {
        array = array
            .insert(
                hash(route),
                tracked(100 + route, route, &source_drops),
                tracked(200 + route, route, &source_drops),
                InsertPolicy::Put,
                &TrackedSemantics,
                &mut (),
                &TrackedValueIdentity,
            )
            .unwrap()
            .map;
    }
    assert_faults(
        &array,
        hash(7),
        7,
        InsertPolicy::Put,
        &["point-insert array path"],
    );

    let mut deep_stages = vec!["point-insert split branch"];
    deep_stages.extend(core::iter::repeat_n("point-insert split route", LEVELS - 2));
    deep_stages.push("point-insert head path");
    assert_faults(
        &head_bitmap,
        hash(1_u64 << 60 | 1),
        9,
        InsertPolicy::Put,
        &deep_stages,
    );

    assert_eq!(source_drops.load(AtomicOrdering::SeqCst), 0);
    drop((array, internal, collision, head_bitmap));
    assert_eq!(source_drops.load(AtomicOrdering::SeqCst), 38);
}

#[test]
fn low_nibbles_route_and_only_a_full_head_becomes_array16() {
    let mut map = OtpHamtMap::new();
    for key in 0..16 {
        map = map
            .insert(
                hash(key),
                key,
                key + 100,
                InsertPolicy::Put,
                &U64Semantics,
                &mut (),
                &U64ValueIdentity,
            )
            .unwrap()
            .map;
    }
    assert!(map.head_is_array());
    assert_eq!(
        map.iter().map(|entry| *entry.key()).collect::<Vec<_>>(),
        (0..16).collect::<Vec<_>>()
    );
    assert_eq!(
        map.iter_rev().map(|entry| *entry.key()).collect::<Vec<_>>(),
        (0..16).rev().collect::<Vec<_>>()
    );
    let removed = map.remove(hash(7), &7, &U64Semantics, &mut ()).unwrap();
    assert_eq!(*removed.removed.unwrap().value(), 107);
    assert!(!removed.map.head_is_array());
}

#[test]
fn physical_events_are_stable_across_clone_and_identical_path_copy() {
    let mut map = OtpHamtMap::new();
    for (route, key) in [(hash(0x10), 1), (hash(0x10), 2), (hash(0x20), 3)] {
        map = map
            .insert(
                route,
                key,
                key + 100,
                InsertPolicy::Put,
                &U64Semantics,
                &mut (),
                &U64ValueIdentity,
            )
            .unwrap()
            .map;
    }
    let root = map.root.as_ref().expect("test map root");
    let root_count = Arc::strong_count(root);
    let expected = physical_trace(&map);
    assert_eq!(Arc::strong_count(root), root_count);

    let cloned = map.clone();
    assert_eq!(Arc::strong_count(root), root_count + 1);
    assert_eq!(physical_trace(&cloned), expected);
    assert_eq!(Arc::strong_count(root), root_count + 1);
    drop(cloned);
    assert_eq!(Arc::strong_count(root), root_count);

    let copied = map
        .insert(
            hash(0x10),
            2,
            102,
            InsertPolicy::Put,
            &U64Semantics,
            &mut (),
            &U64ValueIdentity,
        )
        .unwrap()
        .map;
    assert!(Arc::ptr_eq(
        map.root.as_ref().expect("source root"),
        copied.root.as_ref().expect("copied root")
    ));
    assert_eq!(physical_trace(&copied), expected);
    assert_eq!(Arc::strong_count(root), root_count + 1);
    drop(copied);
    assert_eq!(Arc::strong_count(root), root_count);
}

#[test]
fn physical_events_distinguish_opposite_collision_order() {
    struct CohortSemantics;
    impl KeySemantics<u64> for CohortSemantics {
        type Error = core::convert::Infallible;
        type Workspace = ();

        fn strict_eq(
            &self,
            left: &u64,
            right: &u64,
            _workspace: &mut Self::Workspace,
        ) -> Result<bool, Self::Error> {
            Ok(left == right)
        }

        fn compare(
            &self,
            _left: &u64,
            _right: &u64,
            _workspace: &mut Self::Workspace,
        ) -> Result<Ordering, Self::Error> {
            Ok(Ordering::Equal)
        }
    }

    let build = |keys: [u64; 2]| {
        let mut map = OtpHamtMap::new();
        for key in keys {
            map = map
                .insert(
                    hash(7),
                    key,
                    key + 100,
                    InsertPolicy::Put,
                    &CohortSemantics,
                    &mut (),
                    &U64ValueIdentity,
                )
                .unwrap()
                .map;
        }
        map
    };
    let forward = build([1, 2]);
    let opposite = build([2, 1]);
    assert_ne!(physical_trace(&forward), physical_trace(&opposite));
    assert_eq!(
        forward
            .physical_events()
            .filter_map(|event| match event {
                OtpHamtPhysicalEvent::Entry(entry) => Some(*entry.key()),
                _ => None,
            })
            .collect::<Vec<_>>(),
        vec![1, 2]
    );
    assert_eq!(
        opposite
            .physical_events()
            .filter_map(|event| match event {
                OtpHamtPhysicalEvent::Entry(entry) => Some(*entry.key()),
                _ => None,
            })
            .collect::<Vec<_>>(),
        vec![2, 1]
    );
}

#[test]
fn physical_events_mark_head_and_internal_shapes_with_balanced_boundaries() {
    assert_eq!(
        physical_trace(&OtpHamtMap::new()),
        vec![PhysicalTrace::Empty]
    );

    let bitmap = OtpHamtMap::new()
        .insert(
            hash(1),
            1,
            101,
            InsertPolicy::Put,
            &U64Semantics,
            &mut (),
            &U64ValueIdentity,
        )
        .unwrap()
        .map;
    assert!(matches!(
        physical_trace(&bitmap).first(),
        Some(PhysicalTrace::HeadBitmapStart(_))
    ));

    let mut array = OtpHamtMap::new();
    for key in 0..16 {
        array = array
            .insert(
                hash(key),
                key,
                key + 100,
                InsertPolicy::Put,
                &U64Semantics,
                &mut (),
                &U64ValueIdentity,
            )
            .unwrap()
            .map;
    }
    assert!(matches!(
        physical_trace(&array).first(),
        Some(PhysicalTrace::HeadArray16Start)
    ));

    let mut nested = OtpHamtMap::new();
    for (route, key) in [(hash(0x10), 1), (hash(0x20), 2)] {
        nested = nested
            .insert(
                route,
                key,
                key + 100,
                InsertPolicy::Put,
                &U64Semantics,
                &mut (),
                &U64ValueIdentity,
            )
            .unwrap()
            .map;
    }
    let trace = physical_trace(&nested);
    assert!(
        trace
            .iter()
            .any(|event| matches!(event, PhysicalTrace::BitmapStart(_)))
    );

    let mut boundaries = Vec::new();
    for event in trace {
        match event {
            PhysicalTrace::HeadBitmapStart(_) | PhysicalTrace::HeadArray16Start => {
                boundaries.push(PhysicalTrace::HeadEnd)
            }
            PhysicalTrace::BitmapStart(_) => boundaries.push(PhysicalTrace::BitmapEnd),
            PhysicalTrace::CollisionStart(_, _) => boundaries.push(PhysicalTrace::CollisionEnd),
            PhysicalTrace::CollisionSequenceLeafStart(_)
            | PhysicalTrace::CollisionSequenceBranchStart(_) => {
                boundaries.push(PhysicalTrace::CollisionSequenceEnd)
            }
            PhysicalTrace::HeadEnd
            | PhysicalTrace::BitmapEnd
            | PhysicalTrace::CollisionEnd
            | PhysicalTrace::CollisionSequenceEnd => {
                assert_eq!(boundaries.pop(), Some(event))
            }
            PhysicalTrace::Empty | PhysicalTrace::Entry(_, _, _) => {}
        }
    }
    assert!(boundaries.is_empty());
}

#[test]
fn deleting_a_sibling_keeps_a_lone_collision_below_its_route_node() {
    let collision_hash = hash(0x10);
    let sibling_hash = hash(0x20);
    let mut map = OtpHamtMap::new();
    for (route, key) in [(collision_hash, 1), (collision_hash, 2), (sibling_hash, 3)] {
        map = map
            .insert(
                route,
                key,
                key + 100,
                InsertPolicy::Put,
                &U64Semantics,
                &mut (),
                &U64ValueIdentity,
            )
            .unwrap()
            .map;
    }

    let map = map
        .remove(sibling_hash, &3, &U64Semantics, &mut ())
        .unwrap()
        .map;
    let Some(HeadNode::Bitmap(head)) = map.root.as_deref() else {
        panic!("test map must retain its bitmap head");
    };
    let [Child::Node(route)] = head.children.as_ref() else {
        panic!("lone collision must retain its route node");
    };
    let mut child = &route.children[0];
    for _ in 2..LEVELS {
        let Child::Node(node) = child else {
            panic!("route node must retain the collision path");
        };
        child = &node.children[0];
    }
    let Child::Collision(collision) = child else {
        panic!("final route node must retain the collision child");
    };
    assert_eq!(collision.entries.len(), 2);
    assert_eq!(
        map.iter().map(|entry| *entry.key()).collect::<Vec<_>>(),
        vec![1, 2]
    );
    assert_eq!(
        map.iter_rev().map(|entry| *entry.key()).collect::<Vec<_>>(),
        vec![2, 1]
    );
}

#[test]
fn reverse_iteration_exactly_inverts_nested_physical_order() {
    let mut map = OtpHamtMap::new();
    for (route, key) in [
        (hash(0x10), 1),
        (hash(0x10), 2),
        (hash(0x20), 3),
        (hash(0x21), 4),
        (hash(0xf), 5),
    ] {
        map = map
            .insert(
                route,
                key,
                key + 100,
                InsertPolicy::Put,
                &U64Semantics,
                &mut (),
                &U64ValueIdentity,
            )
            .unwrap()
            .map;
    }

    let forward = map.iter().map(|entry| *entry.key()).collect::<Vec<_>>();
    let reverse = map.iter_rev().map(|entry| *entry.key()).collect::<Vec<_>>();
    assert_eq!(reverse, forward.into_iter().rev().collect::<Vec<_>>());
}

#[test]
fn inline_iterator_covers_the_deepest_route_without_spilling() {
    let mut map = OtpHamtMap::new();
    for key in [0, 1] {
        map = map
            .insert(
                hash(0),
                key,
                key + 100,
                InsertPolicy::Put,
                &U64Semantics,
                &mut (),
                &U64ValueIdentity,
            )
            .unwrap()
            .map;
    }
    for depth in 0..LEVELS {
        let key = depth as u64 + 2;
        let route = 1_u64 << (depth as u32 * BITS_PER_LEVEL);
        map = map
            .insert(
                hash(route),
                key,
                key + 100,
                InsertPolicy::Put,
                &U64Semantics,
                &mut (),
                &U64ValueIdentity,
            )
            .unwrap()
            .map;
    }

    let forward = map.iter().map(|entry| *entry.key()).collect::<Vec<_>>();
    let reverse = map.iter_rev().map(|entry| *entry.key()).collect::<Vec<_>>();
    assert_eq!(forward.len(), LEVELS + 2);
    assert_eq!(reverse, forward.into_iter().rev().collect::<Vec<_>>());

    let mut depth = 0;
    let mut max_depth = 0;
    for event in map.physical_events() {
        match event {
            OtpHamtPhysicalEvent::HeadBitmapStart { .. }
            | OtpHamtPhysicalEvent::HeadArray16Start { .. }
            | OtpHamtPhysicalEvent::BitmapStart { .. }
            | OtpHamtPhysicalEvent::CollisionStart { .. }
            | OtpHamtPhysicalEvent::CollisionSequenceLeafStart { .. }
            | OtpHamtPhysicalEvent::CollisionSequenceBranchStart { .. } => {
                depth += 1;
                max_depth = max_depth.max(depth);
            }
            OtpHamtPhysicalEvent::HeadEnd
            | OtpHamtPhysicalEvent::BitmapEnd
            | OtpHamtPhysicalEvent::CollisionEnd
            | OtpHamtPhysicalEvent::CollisionSequenceEnd => depth -= 1,
            OtpHamtPhysicalEvent::Empty | OtpHamtPhysicalEvent::Entry(_) => {}
        }
    }
    assert_eq!(depth, 0);
    assert_eq!(max_depth, ITER_STACK_CAPACITY + 1);
}

#[test]
fn point_mutation_preserves_first_key_and_scans_complete_collision_run() {
    #[derive(Clone, Debug)]
    struct Key {
        exact: u8,
        cohort: u8,
    }
    struct Semantics;
    impl KeySemantics<Key> for Semantics {
        type Error = core::convert::Infallible;
        type Workspace = ();
        fn strict_eq(
            &self,
            left: &Key,
            right: &Key,
            _workspace: &mut Self::Workspace,
        ) -> Result<bool, Self::Error> {
            Ok(left.exact == right.exact)
        }
        fn compare(
            &self,
            left: &Key,
            right: &Key,
            _workspace: &mut Self::Workspace,
        ) -> Result<Ordering, Self::Error> {
            Ok(left.cohort.cmp(&right.cohort))
        }
    }
    let same_hash = hash(5);
    let first = Key {
        exact: 1,
        cohort: 0,
    };
    let middle = Key {
        exact: 2,
        cohort: 0,
    };
    let last = Key {
        exact: 3,
        cohort: 0,
    };
    let mut map = OtpHamtMap::new();
    for (key, value) in [(first.clone(), 10), (middle, 20), (last, 30)] {
        map = map
            .insert(
                same_hash,
                key,
                value,
                InsertPolicy::Put,
                &Semantics,
                &mut (),
                &U64ValueIdentity,
            )
            .unwrap()
            .map;
    }
    let replacement = map
        .insert(
            same_hash,
            Key {
                exact: 3,
                cohort: 0,
            },
            99,
            InsertPolicy::Put,
            &Semantics,
            &mut (),
            &U64ValueIdentity,
        )
        .unwrap();
    assert!(!replacement.inserted);
    assert_eq!(replacement.previous.unwrap().key().exact, 3);
    assert_eq!(
        replacement
            .map
            .iter()
            .map(|entry| *entry.value())
            .collect::<Vec<_>>(),
        vec![10, 20, 99]
    );
    let removal = replacement
        .map
        .remove(
            same_hash,
            &Key {
                exact: 2,
                cohort: 0,
            },
            &Semantics,
            &mut (),
        )
        .unwrap();
    assert_eq!(removal.removed.unwrap().key().exact, 2);
    assert_eq!(
        removal
            .map
            .iter()
            .map(|entry| entry.key().exact)
            .collect::<Vec<_>>(),
        vec![1, 3]
    );
    assert_eq!(
        removal
            .map
            .iter_rev()
            .map(|entry| entry.key().exact)
            .collect::<Vec<_>>(),
        vec![3, 1]
    );
    assert_eq!(
        removal
            .map
            .get(
                same_hash,
                &Key {
                    exact: 3,
                    cohort: 0,
                },
                &Semantics,
                &mut (),
            )
            .unwrap()
            .entry
            .map(|entry| entry.key().exact),
        Some(3)
    );
}

#[test]
fn changed_value_replaces_the_whole_incoming_key_value_owner() {
    let drops = Arc::new(AtomicUsize::new(0));
    let old_key = tracked(1, 7, &drops);
    let old_value = tracked(10, 0, &drops);
    let map = OtpHamtMap::new()
        .insert(
            hash(5),
            old_key,
            old_value,
            InsertPolicy::Put,
            &TrackedSemantics,
            &mut (),
            &TrackedValueIdentity,
        )
        .unwrap()
        .map;
    let incoming_key = tracked(2, 7, &drops);
    let incoming_value = tracked(20, 0, &drops);
    let replacement = map
        .insert(
            hash(5),
            incoming_key,
            incoming_value,
            InsertPolicy::Put,
            &TrackedSemantics,
            &mut (),
            &TrackedValueIdentity,
        )
        .unwrap();
    let entry = replacement.map.iter().next().unwrap();
    assert_eq!(entry.key().identity, 2);
    assert_eq!(entry.value().identity, 20);
    assert_eq!(replacement.previous.as_ref().unwrap().key().identity, 1);
    assert_eq!(drops.load(AtomicOrdering::SeqCst), 0);
    drop(replacement);
    drop(map);
    assert_eq!(drops.load(AtomicOrdering::SeqCst), 4);
}

#[test]
fn semantic_error_mid_collision_returns_inputs_and_leaves_source_exact() {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum SemanticFailure {
        Armed,
    }
    impl fmt::Display for SemanticFailure {
        fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("armed semantic failure")
        }
    }
    struct Semantics {
        calls: std::cell::Cell<usize>,
        fail_at: std::cell::Cell<Option<usize>>,
    }
    impl KeySemantics<TrackedOwner> for Semantics {
        type Error = SemanticFailure;
        type Workspace = ();
        fn strict_eq(
            &self,
            left: &TrackedOwner,
            right: &TrackedOwner,
            _workspace: &mut Self::Workspace,
        ) -> Result<bool, Self::Error> {
            let call = self.calls.get();
            self.calls.set(call + 1);
            if self.fail_at.get() == Some(call) {
                return Err(SemanticFailure::Armed);
            }
            Ok(left.semantic == right.semantic)
        }
        fn compare(
            &self,
            _left: &TrackedOwner,
            _right: &TrackedOwner,
            _workspace: &mut Self::Workspace,
        ) -> Result<Ordering, Self::Error> {
            Ok(Ordering::Equal)
        }
    }
    struct Identity;
    impl ValueIdentity<TrackedOwner> for Identity {
        fn identical(&self, left: &TrackedOwner, right: &TrackedOwner) -> bool {
            left.identity == right.identity
        }
    }

    let semantics = Semantics {
        calls: std::cell::Cell::new(0),
        fail_at: std::cell::Cell::new(None),
    };
    let source_drops = Arc::new(AtomicUsize::new(0));
    let mut map = OtpHamtMap::new();
    for key in 1..=3 {
        map = map
            .insert(
                hash(9),
                tracked(key, key, &source_drops),
                tracked(key + 100, key + 100, &source_drops),
                InsertPolicy::Put,
                &semantics,
                &mut (),
                &Identity,
            )
            .unwrap()
            .map;
    }
    let root = map.root.as_ref().unwrap().clone();
    semantics.calls.set(0);
    semantics.fail_at.set(Some(1));
    let input_drops = Arc::new(AtomicUsize::new(0));
    let error = match map.insert(
        hash(9),
        tracked(4, 4, &input_drops),
        tracked(104, 104, &input_drops),
        InsertPolicy::Put,
        &semantics,
        &mut (),
        &Identity,
    ) {
        Err(error) => error,
        Ok(_) => panic!("second collision comparison must be armed"),
    };
    assert!(matches!(
        error.cause(),
        OtpHamtError::Semantic(SemanticFailure::Armed)
    ));
    assert_eq!(input_drops.load(AtomicOrdering::SeqCst), 0);
    let (_, key, value) = error.into_parts();
    assert_eq!((key.identity, value.identity), (4, 104));
    assert_eq!(input_drops.load(AtomicOrdering::SeqCst), 0);
    assert!(Arc::ptr_eq(map.root.as_ref().unwrap(), &root));
    assert_eq!(map.len(), 3);
    assert_eq!(source_drops.load(AtomicOrdering::SeqCst), 0);
    drop((key, value));
    assert_eq!(input_drops.load(AtomicOrdering::SeqCst), 2);
    drop((root, map));
    assert_eq!(source_drops.load(AtomicOrdering::SeqCst), 6);
}

#[test]
fn prepared_point_commit_makes_no_semantic_or_value_identity_calls() {
    struct ArmedSemantics<'a> {
        armed: &'a std::cell::Cell<bool>,
        calls: &'a std::cell::Cell<usize>,
    }

    impl KeySemantics<u64> for ArmedSemantics<'_> {
        type Error = Infallible;
        type Workspace = ();

        fn strict_eq(
            &self,
            left: &u64,
            right: &u64,
            _workspace: &mut Self::Workspace,
        ) -> Result<bool, Self::Error> {
            assert!(!self.armed.get(), "strict equality ran during commit");
            self.calls.set(self.calls.get() + 1);
            Ok(left == right)
        }

        fn compare(
            &self,
            left: &u64,
            right: &u64,
            _workspace: &mut Self::Workspace,
        ) -> Result<Ordering, Self::Error> {
            assert!(!self.armed.get(), "key comparison ran during commit");
            self.calls.set(self.calls.get() + 1);
            Ok(left.cmp(right))
        }
    }

    struct ArmedIdentity<'a> {
        armed: &'a std::cell::Cell<bool>,
        calls: &'a std::cell::Cell<usize>,
    }

    impl ValueIdentity<u64> for ArmedIdentity<'_> {
        fn identical(&self, left: &u64, right: &u64) -> bool {
            assert!(!self.armed.get(), "value identity ran during commit");
            self.calls.set(self.calls.get() + 1);
            left == right
        }
    }

    let mut map = OtpHamtMap::new();
    for key in 1..=3 {
        map = insert_u64(&map, hash(9), key, key + 100, InsertPolicy::Put)
            .unwrap()
            .map;
    }
    let armed = std::cell::Cell::new(false);
    let semantic_calls = std::cell::Cell::new(0);
    let identity_calls = std::cell::Cell::new(0);
    let semantics = ArmedSemantics {
        armed: &armed,
        calls: &semantic_calls,
    };
    let identity = ArmedIdentity {
        armed: &armed,
        calls: &identity_calls,
    };
    let mut control = InsertPrepareControl::default();
    let probe = probe_point_insert(
        &map,
        hash(9),
        &3,
        &999,
        InsertPolicy::Put,
        &semantics,
        &mut (),
        &identity,
    )
    .unwrap();
    assert!(semantic_calls.get() >= 3);
    assert_eq!(identity_calls.get(), 1);
    let PointInsertProbeResult::Change(probe) = probe else {
        panic!("changed value must prepare a replacement");
    };
    let incoming = Arc::new(Entry {
        hash: hash(9),
        key: 3,
        value: 999,
    });
    let change = prepare_point_insert_change::<_, _, Infallible>(
        &map,
        hash(9),
        probe,
        &incoming,
        &mut control,
    )
    .unwrap();
    drop(incoming);
    let semantic_calls_before_commit = semantic_calls.get();
    let identity_calls_before_commit = identity_calls.get();
    armed.set(true);
    let mutation = change.commit();
    assert_eq!(semantic_calls.get(), semantic_calls_before_commit);
    assert_eq!(identity_calls.get(), identity_calls_before_commit);
    assert_eq!(
        mutation
            .map
            .iter()
            .map(|entry| (*entry.key(), *entry.value()))
            .collect::<Vec<_>>(),
        vec![(1, 101), (2, 102), (3, 999)]
    );
}

#[test]
fn fixed_hash_stream_is_reproducible_and_axis_sensitive() {
    let first = MapKeyHash64::hash(&("map", 17_u64, [1_u8, 2, 3]));
    let second = MapKeyHash64::hash(&("map", 17_u64, [1_u8, 2, 3]));
    let changed = MapKeyHash64::hash(&("map", 18_u64, [1_u8, 2, 3]));
    assert_eq!(first, second);
    assert_ne!(first, changed);
}

#[test]
fn copied_route_union_matches_single_canonical_hamt_geometry() {
    fn physical_words(map: &OtpHamtMap<u64, u64>) -> u64 {
        map.physical_events()
            .map(|event| match event {
                OtpHamtPhysicalEvent::HeadBitmapStart { child_count, .. }
                | OtpHamtPhysicalEvent::HeadArray16Start { child_count, .. } => {
                    2 + child_count as u64
                }
                OtpHamtPhysicalEvent::BitmapStart { child_count, .. } => 1 + child_count as u64,
                OtpHamtPhysicalEvent::CollisionStart { len, .. } => 1 + len as u64,
                OtpHamtPhysicalEvent::Entry(_) => 2,
                _ => 0,
            })
            .sum()
    }
    let cases = [
        vec![0, 1, 2, 3],
        (0..16).collect(),
        vec![0, 1 << 60, 2 << 60, 3 << 60],
        vec![42; 40],
        (0..80).map(|n| n * 0x111_111).collect(),
    ];
    for routes in cases {
        let mut ordinary = OtpHamtMap::new();
        let mut base = OtpHamtMap::new();
        let mut overlay = OtpHamtMap::new();
        for (key, route) in routes.into_iter().enumerate() {
            let hash = MapKeyHash64::from_raw(route);
            ordinary = insert_u64(&ordinary, hash, key as u64, key as u64, InsertPolicy::Put)
                .unwrap_or_else(|_| panic!("ordinary route insertion succeeds"))
                .map;
            let selected = if key % 3 == 0 {
                &mut overlay
            } else {
                &mut base
            };
            *selected = insert_u64(selected, hash, key as u64, key as u64, InsertPolicy::Put)
                .unwrap_or_else(|_| panic!("disjoint route insertion succeeds"))
                .map;
        }
        let actual = flat_copy_container_words(
            base.iter()
                .map(Entry::hash)
                .chain(overlay.iter().map(Entry::hash)),
        )
        .unwrap();
        assert_eq!(actual, physical_words(&ordinary));
        let (route, key, value) = base
            .iter()
            .next()
            .map(|entry| (entry.hash(), *entry.key(), *entry.value()))
            .expect("each case retains base entries");
        base = base
            .remove(route, &key, &U64Semantics, &mut ())
            .unwrap()
            .map;
        overlay = insert_u64(&overlay, route, key, value + 100, InsertPolicy::Put)
            .unwrap_or_else(|_| panic!("pruned base key moves into overlay"))
            .map;
        ordinary = insert_u64(&ordinary, route, key, value + 100, InsertPolicy::Put)
            .unwrap_or_else(|_| panic!("ordinary update preserves the canonical route"))
            .map;
        assert_eq!(
            flat_copy_container_words(
                base.iter()
                    .map(Entry::hash)
                    .chain(overlay.iter().map(Entry::hash)),
            )
            .unwrap(),
            physical_words(&ordinary)
        );
    }
    assert_eq!(flat_copy_container_words(std::iter::empty()).unwrap(), 0);
}

#[test]
fn encode_checkpoint_work_counts_each_actual_internal_bitmap_once() {
    fn internal(children: &[Child<u64, u64>]) -> usize {
        children
            .iter()
            .map(|child| match child {
                Child::Node(node) => 1 + internal(&node.children),
                Child::Entry(_) | Child::Collision(_) => 0,
            })
            .sum()
    }
    let map = representative_cursor_map(10_000);
    let expected = match map.root.as_deref().expect("representative map head") {
        HeadNode::Bitmap(head) => internal(&head.children),
        HeadNode::Array16(children) => internal(children),
    };
    assert!(
        expected > 0,
        "fixture includes real internal bitmap containers"
    );
    for reverse in [false, true] {
        let mut checkpoint = if reverse {
            map.cursor_rev()
        } else {
            map.cursor()
        }
        .unwrap()
        .checkpoint();
        let mut previous = None;
        let mut charged = 0;
        let mut visited = 0;
        while let Some(current) = checkpoint {
            charged += current.new_internal_bitmap_containers(previous).unwrap();
            // Rejoin the actual original provider after every entry, as the
            // yielding encoder does. The restored route itself is not more work.
            let mut resumed = map.cursor_from_checkpoint(current).unwrap();
            assert!(resumed.current().is_some());
            visited += 1;
            checkpoint = if resumed.advance().unwrap() {
                resumed.checkpoint()
            } else {
                None
            };
            previous = Some(current);
        }
        assert_eq!(visited, map.len());
        assert_eq!(charged, expected);
    }
}

#[test]
fn union_iteration_routes_actual_base_and_overlay_without_a_schedule() {
    for len in [33, 256, 1024, 4096] {
        let rows: Vec<_> = (0..len as u64)
            .map(|key| (MapKeyHash64::hash(&key).get(), key))
            .collect();
        let mut expected = rows.clone();
        expected.sort_by_key(|(hash, key)| (selected_map_iteration_route_order(*hash), *key));
        for base_count in [0, 1, len / 2, len - 1, len] {
            let base = sequential_rows(&rows[..base_count]);
            let overlay = sequential_rows(&rows[base_count..]);
            for reverse in [false, true] {
                let mut path = [0; 2];
                let mut actual = Vec::new();
                loop {
                    let selected = select_union_iteration(&base, &overlay, path, reverse).unwrap();
                    assert_eq!(selected.member, 0);
                    let mut run = Vec::new();
                    for (map, side) in [(&base, &selected.base), (&overlay, &selected.overlay)] {
                        for member in 0..side.len() {
                            let entry = side.entry(member).unwrap();
                            let checkpoint = side.checkpoint(member).unwrap();
                            let rejoined = map.entry_from_checkpoint(checkpoint).unwrap();
                            assert!(std::ptr::eq(entry, rejoined));
                            assert_eq!(*entry.value(), *entry.key() + 100);
                            run.push(*entry.key());
                        }
                    }
                    run.sort_unstable();
                    if reverse {
                        run.reverse();
                    }
                    actual.extend(run);
                    match selected.next {
                        Some(next) => path = next,
                        None => break,
                    }
                }
                let mut wanted: Vec<_> = expected.iter().map(|(_, key)| *key).collect();
                if reverse {
                    wanted.reverse();
                }
                assert_eq!(
                    actual, wanted,
                    "len={len}, base={base_count}, reverse={reverse}"
                );
            }
        }
    }
}

#[test]
fn union_iteration_keeps_virtual_singletons_union_ranks_and_collision_levels() {
    let rows = [
        (0x41, 1),
        (0x41, 2),
        (0x41, 3),
        (0x1041, 4),
        (2, 5),
        (15, 6),
    ];
    let base = sequential_rows(&[rows[0], rows[3], rows[4]]);
    let overlay = sequential_rows(&[rows[1], rows[2], rows[5]]);
    let mut hashes: Vec<_> = rows.iter().map(|(hash, _)| *hash).collect();
    hashes.sort_by_key(|hash| selected_map_iteration_route_order(*hash));
    for reverse in [false, true] {
        for ordinal in 0..hashes.len() {
            let boundary = if reverse {
                ordinal + 1 == hashes.len() || hashes[ordinal] != hashes[ordinal + 1]
            } else {
                ordinal == 0 || hashes[ordinal] != hashes[ordinal - 1]
            };
            if !boundary {
                continue;
            }
            let mut encoded = SelectedMapIterationPath::for_ordinal(ordinal, reverse, hashes.len());
            loop {
                match encoded.step(&hashes) {
                    SelectedMapIterationPathStep::Pending => {}
                    SelectedMapIterationPathStep::Ready { .. } => break,
                    SelectedMapIterationPathStep::Badarg => panic!("valid union path"),
                }
            }
            let path = encoded.encoded_path().unwrap();
            let selected = select_union_iteration(&base, &overlay, path, reverse).unwrap();
            let hash = selected
                .base
                .entry(0)
                .map(|entry| entry.hash().get())
                .or_else(|| selected.overlay.entry(0).map(|entry| entry.hash().get()))
                .unwrap();
            assert_eq!(hash, hashes[ordinal]);
            if hash == 0x41 {
                assert_eq!(selected.base.len(), 1);
                assert_eq!(selected.overlay.len(), 2);
                let mut member_path = path;
                member_path[1] = 2;
                assert_eq!(
                    select_union_iteration(&base, &overlay, member_path, reverse)
                        .unwrap()
                        .member,
                    2
                );
                member_path[1] = 3;
                assert!(select_union_iteration(&base, &overlay, member_path, reverse).is_err());
                for depth in 4..LEVELS {
                    let mut invalid = path;
                    invalid[0] |= 1 << (depth * 4);
                    assert!(select_union_iteration(&base, &overlay, invalid, reverse).is_err());
                }
            } else {
                assert!(
                    select_union_iteration(&base, &overlay, [path[0], u64::MAX], reverse).is_ok()
                );
            }
        }
        assert!(select_union_iteration(&base, &overlay, [15, 0], reverse).is_err());
    }
}

#[test]
fn union_iteration_collision_member_digit_matches_existing_wide_run_law() {
    let base = sequential_rows(&(0..12).map(|key| (0x41, key)).collect::<Vec<_>>());
    let overlay = sequential_rows(&(12..24).map(|key| (0x41, key)).collect::<Vec<_>>());
    let hashes = vec![0x41; 24];
    for reverse in [false, true] {
        for digit in [0, 7, 15, 16, 23, u64::MAX] {
            let mut oracle = SelectedMapIterationPath::new([0, digit], reverse, hashes.len());
            let expected = loop {
                match oracle.step(&hashes) {
                    SelectedMapIterationPathStep::Pending => {}
                    SelectedMapIterationPathStep::Ready { ordinal } => break ordinal,
                    SelectedMapIterationPathStep::Badarg => {
                        panic!("the low member nibble is in range")
                    }
                }
            };
            let selected = select_union_iteration(&base, &overlay, [0, digit], reverse).unwrap();
            assert_eq!(selected.base.len() + selected.overlay.len(), 24);
            assert_eq!(
                selected.member,
                if reverse { 23 - expected } else { expected }
            );
            assert_eq!(selected.next, None);
            for (map, run) in [(&base, &selected.base), (&overlay, &selected.overlay)] {
                for member in 0..run.len() {
                    assert!(std::ptr::eq(
                        run.entry(member).unwrap(),
                        map.entry_from_checkpoint(run.checkpoint(member).unwrap())
                            .unwrap()
                    ));
                }
            }
        }
    }
}
