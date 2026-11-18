use core::mem::{align_of, size_of};
use std::any::Any;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering as AtomicOrdering};
use std::sync::{Arc, Barrier, Weak};

use erly_symbols::Atom;
use proptest::prelude::*;

use crate::binary_storage::BinaryStorage;
use crate::external_manifest::{ExternalManifestDomain, ExternalManifestVmOwner};
use crate::{ErasedResource, MagicPayload, ResourceRef};

use super::super::fragment_lifecycle::FragmentMagicSourceRejection;
use super::super::structural_fragment::{
    FRAGMENT_FUN_METADATA_WORDS, cyclic_tuple_fragment_test_projection,
};
use super::super::{
    FragmentObjectShape, FragmentObjectStart, FragmentReferenceKind, FragmentRootLocation,
    FragmentRootShape, FragmentStorageWord, FragmentVmDomain, FragmentVmOwner, ObjectKind,
    SegmentId, StructuralFragmentSealRejection, StructuralFragmentSegment, WordCount, WordOffset,
    execution_word_proof,
};
use super::*;

#[test]
fn nested_store_hash_order_matches_published_forest() {
    let domains = TestDomains::new();
    let store = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(small(2), small(20)), (small(1), small(10))],
        )
        .unwrap(),
    );
    let root = PersistentRoot::from_nested_store_edge(PersistentNestedStoreEdge::from_shared(
        Arc::clone(&store),
    ));
    let mut ordinary = PersistentSemanticWorkspace::default();
    ordinary.prepare_nested_maps(&[&root], None).unwrap();
    let ordinary_order = ordinary.nested_order_indices.clone();
    let budget = SemanticWorkspaceBudget::new(usize::MAX);
    let mut budgeted = PersistentSemanticWorkspace::default();
    budgeted
        .prepare_nested_maps(&[&root], Some(&budget))
        .unwrap();
    assert_eq!(ordinary_order, budgeted.nested_order_indices);

    let forest = PersistentSemanticForest::from_store(store).unwrap();
    let SemanticValue::Object(object) = forest.root_value_at(0).unwrap() else {
        panic!("published nested map root");
    };
    let fields = (0..4)
        .map(
            |index| match forest.object_field_value_at(0, object, index).unwrap() {
                SemanticValue::Scalar(SemanticScalar::Small(value)) => value.value(),
                _ => panic!("small published map field"),
            },
        )
        .collect::<Vec<_>>();
    assert_eq!(fields, vec![1, 2, 10, 20], "order={ordinary_order:?}");
}

#[test]
fn detached_forest_hashes_retained_raw_hamt_value_through_typed_nodes() {
    let domains = TestDomains::new();
    let pairs = (0..64).map(|key| (key, key + 100)).collect::<Vec<_>>();
    let (raw_map, probe) =
        domains.structural_map_of_small_pairs(FragmentObjectShape::HamtMap, &pairs);
    let store = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(small(1), raw_map)],
        )
        .unwrap(),
    );
    let forest = PersistentSemanticForest::from_store(Arc::clone(&store)).unwrap();
    let SemanticValue::Object(outer) = forest.root_value_at(0).unwrap() else {
        panic!("the detached forest has a Store map root")
    };
    let SemanticValue::Object(nested) = forest.object_field_value_at(0, outer, 1).unwrap() else {
        panic!("the Store value is a nested map")
    };
    assert!(
        forest
            .resident_map_hash_node_at(0, nested)
            .unwrap()
            .is_some(),
        "the retained raw Fragment map needs its typed HAMT route"
    );
    let mut workspace = PersistentSemanticWorkspace::default();
    let original = PersistentRoot::from_nested_store_edge(PersistentNestedStoreEdge::from_shared(
        Arc::clone(&store),
    ));
    assert_eq!(
        exact_semantic_hash(&FixedMapKeyState, &forest.root(0).unwrap())
            .unwrap()
            .0,
        workspace.hash_root(&FixedMapKeyState, &original).unwrap()
    );
    drop((forest, store, original));
    assert!(probe.upgrade().is_none());
}

enum IndependentNode {
    Small(i64),
    BigInt(NumBigInt),
    Float(f64),
    Atom(Atom),
    LocalIdentity(SemanticLocalIdentity),
    Binary {
        data: Vec<u8>,
        bit_start: u64,
        bit_len: u64,
    },
    Nil,
    Tuple(Vec<usize>),
    Cons([usize; 2]),
}

/// Independent typed oracle for representation-neutral evidence.
///
/// This deliberately does not use Fragment words or PersistentRoot. It
/// exercises a second source representation independently of the reusable
/// production workspace.
struct IndependentSemanticSource {
    nodes: Vec<IndependentNode>,
    root: usize,
}

impl IndependentSemanticSource {
    fn value(&self, index: usize) -> Result<SemanticValue<'_, usize>, PersistentMapRejection> {
        match self
            .nodes
            .get(index)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
        {
            IndependentNode::Small(value) => Ok(SemanticValue::Scalar(SemanticScalar::Small(
                CanonicalSmall::new(*value)?,
            ))),
            IndependentNode::BigInt(value) => Ok(SemanticValue::Scalar(SemanticScalar::BigInt(
                CanonicalBigInt::new(value)?,
            ))),
            IndependentNode::Float(value) => Ok(SemanticValue::Scalar(SemanticScalar::Float(
                ExactFiniteFloat::new(*value)?,
            ))),
            IndependentNode::Atom(atom) => Ok(SemanticValue::Scalar(SemanticScalar::Atom(
                SemanticAtom::from_str(atom.as_str()),
            ))),
            IndependentNode::LocalIdentity(identity) => Ok(SemanticValue::Scalar(
                SemanticScalar::LocalIdentity(*identity),
            )),
            IndependentNode::Binary {
                data,
                bit_start,
                bit_len,
            } => Ok(SemanticValue::Scalar(SemanticScalar::Binary(
                SemanticBinary::Borrowed {
                    data,
                    bit_start: *bit_start,
                    bit_len: *bit_len,
                },
            ))),
            IndependentNode::Nil => Ok(SemanticValue::Scalar(SemanticScalar::Nil)),
            IndependentNode::Tuple(_) | IndependentNode::Cons(_) => {
                Ok(SemanticValue::Object(index))
            }
        }
    }

    fn dag_tuple(shared: bool) -> Self {
        let mut nodes = vec![
            IndependentNode::Small(7),
            IndependentNode::Nil,
            IndependentNode::Cons([0, 1]),
        ];
        let right = if shared {
            2
        } else {
            nodes.push(IndependentNode::Cons([0, 1]));
            3
        };
        let root = nodes.len();
        nodes.push(IndependentNode::Tuple(vec![2, right]));
        Self { nodes, root }
    }
}

impl ExactMapKeySemanticSource for IndependentSemanticSource {
    type Object = usize;

    fn root_value(&self) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
        self.value(self.root)
    }

    fn object_header(
        &self,
        object: Self::Object,
    ) -> Result<SemanticObjectHeader<'_>, PersistentMapRejection> {
        match self.nodes.get(object) {
            Some(IndependentNode::Tuple(fields)) => Ok(SemanticObjectHeader::Tuple {
                arity: fields.len(),
            }),
            Some(IndependentNode::Cons(_)) => Ok(SemanticObjectHeader::Cons),
            _ => Err(PersistentMapRejection::InvalidFragmentProjection),
        }
    }

    fn native_record_field_name(
        &self,
        _object: Self::Object,
        _index: usize,
    ) -> Result<&str, PersistentMapRejection> {
        Err(PersistentMapRejection::InvalidFragmentProjection)
    }

    fn object_field_value(
        &self,
        object: Self::Object,
        index: usize,
    ) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
        let field = match self.nodes.get(object) {
            Some(IndependentNode::Tuple(fields)) => fields.get(index).copied(),
            Some(IndependentNode::Cons(fields)) => fields.get(index).copied(),
            _ => None,
        }
        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        self.value(field)
    }
}

#[test]
fn owned_semantic_pair_retries_capacity_and_resumes_deep_graph() {
    let left = IndependentSemanticSource::dag_tuple(true);
    let right = IndependentSemanticSource::dag_tuple(false);
    let expected = exact_semantic_compare(&left, &right).unwrap().0;
    let mut cursor = OwnedSemanticPairCursor::<usize>::new();
    let mut saw_capacity = false;
    let mut saw_pending = false;
    let actual = loop {
        match cursor.resume(&left, &right, 1).unwrap() {
            OwnedSemanticPairProgress::Pending { work_charged: 1 } => {
                saw_pending = true;
            }
            OwnedSemanticPairProgress::NeedCapacity {
                work_charged,
                required_tasks,
                required_seen,
            } => {
                assert_eq!(work_charged, 0);
                saw_capacity = true;
                cursor
                    .reserve_capacity(required_tasks, required_seen)
                    .unwrap();
            }
            OwnedSemanticPairProgress::Ready { ordering, .. } => break ordering,
            _ => panic!("pair cursor exceeded its one-step budget"),
        }
    };
    assert!(saw_capacity);
    assert!(saw_pending);
    assert_eq!(actual, expected);
    assert_eq!(actual, Ordering::Equal);
}

#[test]
fn owned_semantic_pair_compares_binary_chunks_across_yields() {
    let mut left_bytes = vec![0_u8; 17];
    let mut right_bytes = left_bytes.clone();
    left_bytes[16] = 3;
    right_bytes[16] = 4;
    let left = IndependentSemanticSource {
        nodes: vec![IndependentNode::Binary {
            data: left_bytes,
            bit_start: 0,
            bit_len: 136,
        }],
        root: 0,
    };
    let right = IndependentSemanticSource {
        nodes: vec![IndependentNode::Binary {
            data: right_bytes,
            bit_start: 0,
            bit_len: 136,
        }],
        root: 0,
    };
    let mut cursor = OwnedSemanticPairCursor::<usize>::new();
    let mut pending = 0;
    let ordering = loop {
        match cursor.resume(&left, &right, 1).unwrap() {
            OwnedSemanticPairProgress::Pending { work_charged: 1 } => pending += 1,
            OwnedSemanticPairProgress::NeedCapacity {
                required_tasks,
                required_seen,
                ..
            } => cursor
                .reserve_capacity(required_tasks, required_seen)
                .unwrap(),
            OwnedSemanticPairProgress::Ready { ordering, .. } => break ordering,
            _ => panic!("pair cursor exceeded its one-step budget"),
        }
    };
    assert!(pending >= 3);
    assert_eq!(ordering, Ordering::Less);
}

#[test]
fn owned_semantic_pair_indexes_fragment_bignum_limbs_across_yields() {
    let domains = TestDomains::new();
    let magnitude = NumBigInt::from(1_u8) << 192_u32;
    let (left, _) = domains.boxed_bigint(&(magnitude.clone() + NumBigInt::from(3_u8)));
    let (right, _) = domains.boxed_bigint(&(magnitude + NumBigInt::from(4_u8)));
    let left_source = PersistentRootSemanticSource::new(&left).unwrap();
    let right_source = PersistentRootSemanticSource::new(&right).unwrap();
    let mut cursor = OwnedSemanticPairCursor::<ResolvedFragmentRoot>::new();
    let mut pending = 0;
    let ordering = loop {
        match cursor.resume(&left_source, &right_source, 1).unwrap() {
            OwnedSemanticPairProgress::Pending { work_charged: 1 } => pending += 1,
            OwnedSemanticPairProgress::NeedCapacity {
                required_tasks,
                required_seen,
                ..
            } => cursor
                .reserve_capacity(required_tasks, required_seen)
                .unwrap(),
            OwnedSemanticPairProgress::Ready { ordering, .. } => break ordering,
            _ => panic!("bignum comparison exceeded its one-step budget"),
        }
    };
    assert!(pending >= 4);
    assert_eq!(ordering, Ordering::Less);
}

#[test]
fn owned_semantic_discovery_unions_separate_roots_in_one_backing() {
    let domains = TestDomains::new();
    let proof = execution_word_proof();
    let segment = SegmentId::new(1).unwrap();
    let structural = proof.structural_fragment_segment(
        segment,
        WordCount::new(12).unwrap(),
        vec![
            proof.fragment_header(ObjectKind::Tuple, 1).unwrap(),
            proof.fragment_small(1).unwrap(),
            proof.fragment_header(ObjectKind::FlatMap, 3).unwrap(),
            FragmentStorageWord::from_region_set_scalar(1),
            proof.fragment_local(
                FragmentReferenceKind::Boxed,
                segment,
                WordOffset::new(0).unwrap(),
            ),
            proof.fragment_small(10).unwrap(),
            proof.fragment_header(ObjectKind::Tuple, 1).unwrap(),
            proof.fragment_small(2).unwrap(),
            proof.fragment_header(ObjectKind::FlatMap, 3).unwrap(),
            FragmentStorageWord::from_region_set_scalar(1),
            proof.fragment_local(
                FragmentReferenceKind::Boxed,
                segment,
                WordOffset::new(6).unwrap(),
            ),
            proof.fragment_small(20).unwrap(),
        ],
        vec![
            proof.fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Tuple),
            proof.fragment_object_start(WordOffset::new(2).unwrap(), FragmentObjectShape::FlatMap),
            proof.fragment_object_start(WordOffset::new(6).unwrap(), FragmentObjectShape::Tuple),
            proof.fragment_object_start(WordOffset::new(8).unwrap(), FragmentObjectShape::FlatMap),
        ],
    );
    let roots = vec![
        proof.fragment_root_location(
            FragmentRootShape::Boxed,
            segment,
            WordOffset::new(2).unwrap(),
        ),
        proof.fragment_root_location(
            FragmentRootShape::Boxed,
            segment,
            WordOffset::new(8).unwrap(),
        ),
    ];
    let candidate = proof.fragment_storage_seal_candidate(vec![structural], roots);
    let (storage, _) = candidate.seal().unwrap().into_parts();
    let shared = domains
        .fragment_domain
        .begin_local(
            storage,
            domains.fragment_domain.empty_local_manifest().unwrap(),
        )
        .unwrap()
        .seal()
        .unwrap()
        .into_shared()
        .unwrap();
    let mut roots = shared.publish_roots().unwrap().into_roots();
    drop(shared);
    let second = PersistentRoot::from_owned_semantic_fragment(roots.pop().unwrap());
    let first = OwnedTerm::from_persistent_map_pair_fragment(roots.pop().unwrap());
    let mut discovery = OwnedSemanticMapDiscovery::new(first);
    loop {
        match discovery.resume(1).unwrap() {
            OwnedSemanticMapDiscoveryProgress::Pending { work_charged: 1 } => {}
            OwnedSemanticMapDiscoveryProgress::NeedCapacity { required, .. } => {
                discovery.reserve_capacity(required).unwrap();
            }
            OwnedSemanticMapDiscoveryProgress::Ready { .. } => break,
            _ => panic!("Fragment discovery exceeded its one-step budget"),
        }
    }
    assert_eq!(discovery.maps.len(), 1);
    discovery.register_same_backing_root(&second).unwrap();
    loop {
        match discovery.resume(1).unwrap() {
            OwnedSemanticMapDiscoveryProgress::Pending { work_charged: 1 } => {}
            OwnedSemanticMapDiscoveryProgress::NeedCapacity { required, .. } => {
                discovery.reserve_capacity(required).unwrap();
            }
            OwnedSemanticMapDiscoveryProgress::Ready { .. } => break,
            _ => panic!("additional Fragment root exceeded its one-step budget"),
        }
    }
    assert_eq!(discovery.maps.len(), 2);
    assert_eq!(discovery.postorder.len(), 2);
}

#[test]
fn owned_exact_comparison_retains_selected_paths_across_bounded_slices() {
    let domains = TestDomains::new();
    let (left, _) = domains.flat_map_of_small_pairs(&[(1, 10)]);
    let (right, _) = domains.flat_map_of_small_pairs(&[(1, 20)]);
    let owned = |root: PersistentRoot| {
        let PersistentMapPairRoot::Fragment(root) = root.into_map_pair_root() else {
            panic!("fixture lost its Fragment root");
        };
        OwnedTerm::from_persistent_map_pair_fragment(root)
    };
    let left = owned(left);
    let right = owned(right);
    let (_domain, lease) =
        super::super::term_domain::TermDomainOwner::from_runtime_claim(domains.vm.clone());
    for (key, expected) in [(1, Some(10)), (2, None)] {
        let mut lookup = OwnedTermExactCompareWorkspace::for_map_lookup(
            left.clone(),
            OwnedTerm::portable_small(key).unwrap(),
            Default::default(),
        );
        loop {
            match lookup.resume_map_lookup(1) {
                Ok(OwnedTermExactCompareProgress::Pending { work_charged }) => {
                    assert_eq!(work_charged, 1)
                }
                Ok(OwnedTermExactCompareProgress::Ready { work_charged, .. }) => {
                    assert_eq!(work_charged, 1);
                    break;
                }
                Err(_) => panic!("valid retained map lookup refused"),
            }
        }
        let result = match lookup.finish_map_lookup(&lease) {
            Ok(result) => result,
            Err(_) => panic!("valid selected map value refused"),
        };
        assert_eq!(
            result.as_ref().and_then(OwnedTerm::as_portable_small),
            expected
        );
        assert!(lookup.finish_map_lookup(&lease).is_err());
    }
    let mut retry = OwnedTermExactCompareWorkspace::new(
        left.clone(),
        right.clone(),
        std::collections::VecDeque::from([1]),
        std::collections::VecDeque::from([1]),
    );
    arm_semantic_reserve_fault(0);
    loop {
        match retry.resume(1) {
            Ok(OwnedTermExactCompareProgress::Pending { work_charged }) => {
                assert_eq!(work_charged, 1)
            }
            Err(refusal) => {
                assert!(refusal.is_storage_refusal());
                assert!(refusal.work_charged <= 1);
                break;
            }
            Ok(OwnedTermExactCompareProgress::Ready { .. }) => {
                panic!("source reservation fault did not fire")
            }
        }
    }
    assert_eq!(clear_semantic_reserve_fault(), (false, 1));
    loop {
        match retry.resume(1) {
            Ok(OwnedTermExactCompareProgress::Pending { work_charged }) => {
                assert_eq!(work_charged, 1)
            }
            Ok(OwnedTermExactCompareProgress::Ready { ordering, .. }) => {
                assert_eq!(ordering, Ordering::Less);
                break;
            }
            Err(_) => panic!("retained selected path did not recover after storage refusal"),
        }
    }
    for (path, expected) in [
        (
            std::collections::VecDeque::new(),
            OwnedTermContainerShape::Map { pair_count: 1 },
        ),
        (
            std::collections::VecDeque::from([1]),
            OwnedTermContainerShape::Other,
        ),
    ] {
        let mut projection =
            OwnedTermExactCompareWorkspace::for_container_shape(left.clone(), path);
        loop {
            match projection.resume_container_shape(1) {
                Ok(OwnedTermContainerShapeProgress::Pending { work_charged }) => {
                    assert_eq!(work_charged, 1)
                }
                Ok(OwnedTermContainerShapeProgress::Ready {
                    work_charged,
                    shape,
                }) => {
                    assert_eq!(work_charged, 1);
                    assert_eq!(shape, expected);
                    break;
                }
                Err(_) => panic!("valid selected map shape refused"),
            }
        }
    }
    for (child, expected) in [(0, Ordering::Equal), (1, Ordering::Less)] {
        let mut comparison = OwnedTermExactCompareWorkspace::new(
            left.clone(),
            right.clone(),
            std::collections::VecDeque::from([child]),
            std::collections::VecDeque::from([child]),
        );
        let Err(refusal) = comparison.resume(0) else {
            panic!("zero budget must refuse without consuming source paths");
        };
        assert!(!refusal.is_storage_refusal());
        assert_eq!(refusal.work_charged, 0);
        loop {
            match comparison.resume(1) {
                Ok(OwnedTermExactCompareProgress::Pending { work_charged }) => {
                    assert_eq!(work_charged, 1);
                }
                Ok(OwnedTermExactCompareProgress::Ready {
                    work_charged,
                    ordering,
                }) => {
                    assert_eq!(work_charged, 1);
                    assert_eq!(ordering, expected);
                    break;
                }
                Err(_) => panic!("valid selected map path refused"),
            }
        }
    }
}

#[test]
fn owned_semantic_cross_backing_census_reaches_store_and_foreign_fragment() {
    let domains = TestDomains::new();
    let (initial_root, initial_probe) = domains.flat_map_of_small_pairs(&[(1, 10)]);
    let PersistentMapPairRoot::Fragment(initial_root) = initial_root.into_map_pair_root() else {
        panic!("fixture lost its Fragment root");
    };
    let mut initial =
        OwnedSemanticMapDiscovery::new(OwnedTerm::from_persistent_map_pair_fragment(initial_root));
    loop {
        match initial.resume(1).unwrap() {
            OwnedSemanticMapDiscoveryProgress::Pending { .. } => {}
            OwnedSemanticMapDiscoveryProgress::NeedCapacity { required, .. } => {
                initial.reserve_capacity(required).unwrap();
            }
            OwnedSemanticMapDiscoveryProgress::Ready { .. } => break,
        }
    }
    let (foreign_root, foreign_probe) = domains.flat_map_of_small_pairs(&[(2, 20)]);
    let leaf = PersistentMapStore::from_hamt_pairs_last_wins(
        domains.vm.clone(),
        vec![(small(7), small(70))],
    )
    .unwrap()
    .into_nested_root(&domains.vm)
    .unwrap();
    let opaque_child = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(small(8), small(80))],
        )
        .unwrap(),
    );
    let (opaque_root, opaque_probe) = domains.opaque_store_map(Arc::clone(&opaque_child));
    // This test exercises the read-only semantic sorter. The point
    // insertion hash path does not admit an opaque Fragment key, so use
    // distinct preplanned physical hashes as other Store tests do.
    let mut workspace = PersistentSemanticWorkspace::default();
    let map = match OtpHamtMap::build_preplanned(
        vec![
            PreplannedRow::new(MapKeyHash64::from_raw(1), foreign_root, small(1)),
            PreplannedRow::new(MapKeyHash64::from_raw(2), leaf, small(3)),
            PreplannedRow::new(MapKeyHash64::from_raw(3), opaque_root, small(4)),
        ],
        &PersistentSemantics,
        &mut workspace,
    ) {
        Ok(map) => map,
        Err(_) => panic!("preplanned cross-backing Store rows must build"),
    };
    let outer = Arc::new(PersistentMapStore {
        vm: domains.vm.clone(),
        map,
        order_lineage: PersistentMapOrderLineage::HamtDynamic,
    });
    drop(opaque_child);
    initial.opaque_maps.push(OwnedSemanticOpaqueMap {
        locus: initial.maps[0],
        store: outer,
    });
    let mut cross = OwnedSemanticCrossBackingDiscovery::new(initial).unwrap();
    loop {
        match cross.resume(1).unwrap() {
            OwnedSemanticCrossBackingProgress::Pending { work_charged: 1 } => {}
            OwnedSemanticCrossBackingProgress::NeedStoreCapacity { required, .. } => {
                cross.reserve_store_capacity(required).unwrap();
            }
            OwnedSemanticCrossBackingProgress::NeedForeignCapacity {
                required_sources,
                required_indices,
                ..
            } => cross
                .reserve_foreign_capacity(required_sources, required_indices)
                .unwrap(),
            OwnedSemanticCrossBackingProgress::NeedMapCapacity {
                source, required, ..
            } => cross.reserve_map_capacity(source, required).unwrap(),
            OwnedSemanticCrossBackingProgress::Ready { .. } => break,
            _ => panic!("cross-backing census exceeded its one-step budget"),
        }
    }
    assert_eq!(cross.nested.stores.len(), 3);
    assert_eq!(cross.nested.fragment_roots.len(), 2);
    assert_eq!(cross.foreign.as_ref().unwrap().sources.len(), 2);
    let mut cohort = OwnedSemanticFragmentScheduleCohort::new(cross).unwrap();
    loop {
        match cohort.resume(1).unwrap() {
            OwnedSemanticFragmentCohortProgress::Pending { work_charged: 1 } => {}
            OwnedSemanticFragmentCohortProgress::NeedCapacity {
                required_sorted, ..
            } => cohort.reserve_sorted(required_sorted).unwrap(),
            OwnedSemanticFragmentCohortProgress::NeedOrderCapacity { required, .. } => {
                cohort.reserve_order_capacity(required).unwrap();
            }
            OwnedSemanticFragmentCohortProgress::NeedScratch { required, .. } => {
                cohort.reserve_scratch(required).unwrap();
            }
            OwnedSemanticFragmentCohortProgress::NeedPairCapacity {
                required_tasks,
                required_seen,
                ..
            } => cohort
                .reserve_pair_capacity(required_tasks, required_seen)
                .unwrap(),
            OwnedSemanticFragmentCohortProgress::Ready { .. } => break,
            _ => panic!("Fragment cohort exceeded its one-step budget"),
        }
    }
    assert_eq!(cohort.sorted.len(), 3);
    assert_eq!(cohort.sorted[0].builder.pair_indices, [0]);
    let mut schedule = OwnedSemanticCrossBackingSchedule::new(cohort).unwrap();
    loop {
        match schedule.resume(1).unwrap() {
            OwnedSemanticCrossBackingScheduleProgress::Pending { work_charged: 1 } => {}
            OwnedSemanticCrossBackingScheduleProgress::NeedOrderCapacity { required, .. } => {
                schedule.reserve_order_capacity(required).unwrap()
            }
            OwnedSemanticCrossBackingScheduleProgress::NeedOverrideCapacity {
                required, ..
            } => schedule.reserve_override_capacity(required).unwrap(),
            OwnedSemanticCrossBackingScheduleProgress::NeedDependencyCapacity {
                required, ..
            } => schedule.reserve_dependency_capacity(required).unwrap(),
            OwnedSemanticCrossBackingScheduleProgress::NeedDependencyGraphCapacity {
                required_ranges,
                required_edges,
                ..
            } => schedule
                .reserve_dependency_graph_capacity(required_ranges, required_edges)
                .unwrap(),
            OwnedSemanticCrossBackingScheduleProgress::NeedFragmentDependencyCapacity {
                required,
                ..
            } => schedule
                .reserve_fragment_dependency_capacity(required)
                .unwrap(),
            OwnedSemanticCrossBackingScheduleProgress::NeedScratch { required, .. } => {
                schedule.reserve_scratch(required).unwrap();
            }
            OwnedSemanticCrossBackingScheduleProgress::NeedPairCapacity {
                required_tasks,
                required_seen,
                ..
            } => schedule
                .reserve_pair_capacity(required_tasks, required_seen)
                .unwrap(),
            OwnedSemanticCrossBackingScheduleProgress::Ready { .. } => break,
            _ => panic!("cross-backing schedule exceeded its one-step budget"),
        }
    }
    let Some(OwnedSemanticCrossBackingStoreState::Ready(sorter)) = schedule.store.as_ref() else {
        panic!("Store schedule did not retain its sorted source");
    };
    assert_eq!(sorter.builder.orders.len(), 3);
    assert_eq!(sorter.builder.order_indices.len(), 5);
    assert_eq!(sorter.postorder.len(), 3);
    assert_eq!(sorter.postorder.last(), Some(&0));
    assert_eq!(sorter.dependency_ranges[0].len, 2);
    assert!(schedule.overrides_complete);
    assert_eq!(schedule.fragment_map_store_overrides.len(), 2);
    let store_root = PersistentRoot::from_nested_store_edge(
        PersistentNestedStoreEdge::from_shared(Arc::clone(&sorter.builder.discovery.stores[0])),
    );
    loop {
        match schedule.resume_overrides(1).unwrap() {
            OwnedSemanticOverrideProgress::Pending { work_charged: 1 } => {}
            OwnedSemanticOverrideProgress::NeedCapacity { required, .. } => {
                schedule.reserve_override_capacity(required).unwrap();
            }
            OwnedSemanticOverrideProgress::Ready { .. } => break,
            _ => panic!("opaque map route exceeded its one-step budget"),
        }
    }
    assert_eq!(schedule.fragment_map_store_overrides.len(), 2);
    let fragment_edge = |owner: usize| {
        schedule
            .fragments
            .get(owner)
            .and_then(|sorter| sorter.builder.discovery.edge.as_ref())
    };
    let nested_store = |store: usize| {
        let Some(OwnedSemanticCrossBackingStoreState::Ready(sorter)) = schedule.store.as_ref()
        else {
            return None;
        };
        sorter.builder.discovery.stores.get(store)
    };
    let left = schedule
        .borrowed_source(&store_root, &fragment_edge, &nested_store)
        .unwrap();
    let right = schedule
        .borrowed_source(&store_root, &fragment_edge, &nested_store)
        .unwrap();
    let mut pair = OwnedSemanticPairCursor::<PreparedSemanticObject>::new();
    loop {
        match pair.resume(&left, &right, 1).unwrap() {
            OwnedSemanticPairProgress::Pending { work_charged: 1 } => {}
            OwnedSemanticPairProgress::NeedCapacity {
                required_tasks,
                required_seen,
                ..
            } => pair
                .reserve_capacity(required_tasks, required_seen)
                .unwrap(),
            OwnedSemanticPairProgress::Ready { ordering, .. } => {
                assert_eq!(ordering, Ordering::Equal);
                break;
            }
            _ => panic!("borrowed mixed comparison exceeded its one-step budget"),
        }
    }
    drop(pair);
    drop(store_root);
    drop(schedule);
    assert!(initial_probe.upgrade().is_none());
    assert!(foreign_probe.upgrade().is_none());
    assert!(opaque_probe.upgrade().is_none());
}

#[test]
fn owned_semantic_pair_retains_independent_fragment_roots() {
    use super::super::term_domain::TermDomainOwner;

    let domains = TestDomains::new();
    let (_domain, lease) = TermDomainOwner::from_runtime_claim(domains.vm.clone());
    let (_foreign_domain, foreign_lease) =
        TermDomainOwner::from_runtime_claim(VmIdentityDomain::new());
    let (left, left_probe) = domains.flat_map_of_small_pairs(&[(1, 10), (2, 20)]);
    let (right, right_probe) = domains.flat_map_of_small_pairs(&[(1, 10), (2, 20)]);
    let PersistentMapPairRoot::Fragment(left) = left.into_map_pair_root() else {
        panic!("left fixture lost its Fragment root");
    };
    let PersistentMapPairRoot::Fragment(right) = right.into_map_pair_root() else {
        panic!("right fixture lost its Fragment root");
    };
    let mut initial =
        OwnedSemanticMapDiscovery::new(OwnedTerm::from_persistent_map_pair_fragment(left));
    loop {
        match initial.resume(1).unwrap() {
            OwnedSemanticMapDiscoveryProgress::Pending { .. } => {}
            OwnedSemanticMapDiscoveryProgress::NeedCapacity { required, .. } => {
                initial.reserve_capacity(required).unwrap();
            }
            OwnedSemanticMapDiscoveryProgress::Ready { .. } => break,
        }
    }
    let mut cross = OwnedSemanticCrossBackingDiscovery::new_pair(
        initial,
        OwnedTerm::from_persistent_map_pair_fragment(right),
    )
    .unwrap();
    loop {
        match cross.resume(1).unwrap() {
            OwnedSemanticCrossBackingProgress::Pending { .. } => {}
            OwnedSemanticCrossBackingProgress::NeedInitialCapacity { required, .. } => {
                cross.reserve_initial_capacity(required).unwrap();
            }
            OwnedSemanticCrossBackingProgress::NeedStoreCapacity { required, .. } => {
                cross.reserve_store_capacity(required).unwrap();
            }
            OwnedSemanticCrossBackingProgress::NeedForeignCapacity {
                required_sources,
                required_indices,
                ..
            } => cross
                .reserve_foreign_capacity(required_sources, required_indices)
                .unwrap(),
            OwnedSemanticCrossBackingProgress::NeedMapCapacity {
                source, required, ..
            } => cross.reserve_map_capacity(source, required).unwrap(),
            OwnedSemanticCrossBackingProgress::Ready { .. } => break,
        }
    }
    assert_eq!(cross.nested.fragment_roots.len(), 1);
    let mut cohort = OwnedSemanticFragmentScheduleCohort::new(cross).unwrap();
    loop {
        match cohort.resume(1).unwrap() {
            OwnedSemanticFragmentCohortProgress::Pending { .. } => {}
            OwnedSemanticFragmentCohortProgress::NeedCapacity {
                required_sorted, ..
            } => cohort.reserve_sorted(required_sorted).unwrap(),
            OwnedSemanticFragmentCohortProgress::NeedOrderCapacity { required, .. } => {
                cohort.reserve_order_capacity(required).unwrap();
            }
            OwnedSemanticFragmentCohortProgress::NeedScratch { required, .. } => {
                cohort.reserve_scratch(required).unwrap();
            }
            OwnedSemanticFragmentCohortProgress::NeedPairCapacity {
                required_tasks,
                required_seen,
                ..
            } => cohort
                .reserve_pair_capacity(required_tasks, required_seen)
                .unwrap(),
            OwnedSemanticFragmentCohortProgress::Ready { .. } => break,
        }
    }
    let mut schedule = OwnedSemanticCrossBackingSchedule::new(cohort).unwrap();
    loop {
        match schedule.resume(1).unwrap() {
            OwnedSemanticCrossBackingScheduleProgress::Pending { .. } => {}
            OwnedSemanticCrossBackingScheduleProgress::NeedOrderCapacity { required, .. } => {
                schedule.reserve_order_capacity(required).unwrap()
            }
            OwnedSemanticCrossBackingScheduleProgress::NeedOverrideCapacity {
                required, ..
            } => schedule.reserve_override_capacity(required).unwrap(),
            OwnedSemanticCrossBackingScheduleProgress::NeedDependencyCapacity {
                required, ..
            } => schedule.reserve_dependency_capacity(required).unwrap(),
            OwnedSemanticCrossBackingScheduleProgress::NeedDependencyGraphCapacity {
                required_ranges,
                required_edges,
                ..
            } => schedule
                .reserve_dependency_graph_capacity(required_ranges, required_edges)
                .unwrap(),
            OwnedSemanticCrossBackingScheduleProgress::NeedFragmentDependencyCapacity {
                required,
                ..
            } => schedule
                .reserve_fragment_dependency_capacity(required)
                .unwrap(),
            OwnedSemanticCrossBackingScheduleProgress::NeedScratch { required, .. } => {
                schedule.reserve_scratch(required).unwrap();
            }
            OwnedSemanticCrossBackingScheduleProgress::NeedPairCapacity {
                required_tasks,
                required_seen,
                ..
            } => schedule
                .reserve_pair_capacity(required_tasks, required_seen)
                .unwrap(),
            OwnedSemanticCrossBackingScheduleProgress::Ready { .. } => break,
        }
    }
    let retained = {
        let fragment_edge = |owner: usize| {
            schedule
                .fragments
                .get(owner)
                .and_then(|sorter| sorter.builder.discovery.edge.as_ref())
        };
        let nested_store = |store: usize| {
            let Some(OwnedSemanticCrossBackingStoreState::Ready(sorter)) = schedule.store.as_ref()
            else {
                return None;
            };
            sorter.builder.discovery.stores.get(store)
        };
        let (left, right) = schedule
            .borrowed_pair_sources(&fragment_edge, &nested_store)
            .unwrap();
        let mut pair = OwnedSemanticPairCursor::<PreparedSemanticObject>::new();
        loop {
            match pair.resume(&left, &right, 1).unwrap() {
                OwnedSemanticPairProgress::Pending { .. } => {}
                OwnedSemanticPairProgress::NeedCapacity {
                    required_tasks,
                    required_seen,
                    ..
                } => pair
                    .reserve_capacity(required_tasks, required_seen)
                    .unwrap(),
                OwnedSemanticPairProgress::Ready { ordering, .. } => {
                    assert_eq!(ordering, Ordering::Equal);
                    break;
                }
            }
        }
        pair.reset_after_ready().unwrap();
        let mut left_key = OwnedSemanticRoleCursor::new(vec![1].into_boxed_slice());
        let mut right_key = OwnedSemanticRoleCursor::new(vec![1].into_boxed_slice());
        loop {
            match left_key.resume(&left, 1).unwrap() {
                OwnedSemanticRoleProgress::Pending { work_charged: 1 } => {}
                OwnedSemanticRoleProgress::Ready { .. } => break,
                _ => panic!("left key role exceeded its one-step budget"),
            }
        }
        loop {
            match right_key.resume(&right, 1).unwrap() {
                OwnedSemanticRoleProgress::Pending { work_charged: 1 } => {}
                OwnedSemanticRoleProgress::Ready { .. } => break,
                _ => panic!("right key role exceeded its one-step budget"),
            }
        }
        let left_key = PreparedSemanticLocusSource {
            source: &left,
            locus: left_key.selected().unwrap(),
        };
        let right_key = PreparedSemanticLocusSource {
            source: &right,
            locus: right_key.selected().unwrap(),
        };
        loop {
            match pair.resume(&left_key, &right_key, 1).unwrap() {
                OwnedSemanticPairProgress::Pending { work_charged: 1 } => {}
                OwnedSemanticPairProgress::NeedCapacity {
                    required_tasks,
                    required_seen,
                    ..
                } => pair
                    .reserve_capacity(required_tasks, required_seen)
                    .unwrap(),
                OwnedSemanticPairProgress::Ready { ordering, .. } => {
                    assert_eq!(ordering, Ordering::Equal);
                    break;
                }
                _ => panic!("selected map key comparison exceeded its one-step budget"),
            }
        }
        let mut lookup =
            OwnedSemanticMapLookupCursor::new(OwnedSemanticValueLocus::Root, right_key.locus);
        loop {
            match lookup.resume(&left, &right, 1).unwrap() {
                OwnedSemanticMapLookupProgress::Pending { work_charged: 1 } => {}
                OwnedSemanticMapLookupProgress::NeedCapacity {
                    required_tasks,
                    required_seen,
                    ..
                } => lookup
                    .reserve_capacity(required_tasks, required_seen)
                    .unwrap(),
                OwnedSemanticMapLookupProgress::Found { .. } => break,
                _ => panic!("cross-backing map lookup did not find its key"),
            }
        }
        let found = PreparedSemanticLocusSource {
            source: &left,
            locus: lookup.selected_value().unwrap().unwrap(),
        };
        let mut right_value = OwnedSemanticRoleCursor::new(vec![3].into_boxed_slice());
        loop {
            match right_value.resume(&right, 1).unwrap() {
                OwnedSemanticRoleProgress::Pending { work_charged: 1 } => {}
                OwnedSemanticRoleProgress::Ready { .. } => break,
                _ => panic!("right value role exceeded its one-step budget"),
            }
        }
        let right_value = PreparedSemanticLocusSource {
            source: &right,
            locus: right_value.selected().unwrap(),
        };
        pair.reset_after_ready().unwrap();
        loop {
            match pair.resume(&found, &right_value, 1).unwrap() {
                OwnedSemanticPairProgress::Pending { work_charged: 1 } => {}
                OwnedSemanticPairProgress::NeedCapacity {
                    required_tasks,
                    required_seen,
                    ..
                } => pair
                    .reserve_capacity(required_tasks, required_seen)
                    .unwrap(),
                OwnedSemanticPairProgress::Ready { ordering, .. } => {
                    assert_eq!(ordering, Ordering::Equal);
                    break;
                }
                _ => panic!("selected map value comparison exceeded its one-step budget"),
            }
        }
        let mut missing =
            OwnedSemanticMapLookupCursor::new(OwnedSemanticValueLocus::Root, right_value.locus);
        loop {
            match missing.resume(&left, &right, 1).unwrap() {
                OwnedSemanticMapLookupProgress::Pending { work_charged: 1 } => {}
                OwnedSemanticMapLookupProgress::NeedCapacity {
                    required_tasks,
                    required_seen,
                    ..
                } => missing
                    .reserve_capacity(required_tasks, required_seen)
                    .unwrap(),
                OwnedSemanticMapLookupProgress::Missing { .. } => break,
                _ => panic!("cross-backing map lookup found an absent key"),
            }
        }
        assert!(missing.selected_value().unwrap().is_none());
        assert!(matches!(missing.finish_owned(&left, &lease), Ok(None)));
        assert!(matches!(
            missing.finish_owned(&left, &lease),
            Err(OwnedSemanticMapLookupFinishRejection::AlreadyFinished)
        ));
        let retained = match lookup.finish_owned(&left, &lease) {
            Ok(Some(retained)) => retained,
            _ => panic!("cross-backing map lookup did not retain its value"),
        };
        assert!(matches!(
            lookup.finish_owned(&left, &lease),
            Err(OwnedSemanticMapLookupFinishRejection::AlreadyFinished)
        ));
        let store = Arc::new(
            PersistentMapStore::from_hamt_pairs_last_wins(
                domains.vm.clone(),
                vec![(small(1), small(10))],
            )
            .unwrap(),
        );
        let nested_probe = Arc::downgrade(&store);
        let mut nested_lookup = OwnedSemanticMapLookupCursor::new(
            OwnedSemanticValueLocus::Root,
            OwnedSemanticValueLocus::Root,
        );
        nested_lookup.found = Some(OwnedSemanticValueLocus::Root);
        nested_lookup.retained = Some(OwnedSemanticRetainedMapValue::Nested(
            PersistentNestedStoreEdge::from_shared(Arc::clone(&store)),
        ));
        drop(store);
        assert!(matches!(
            nested_lookup.finish_owned(&left, &foreign_lease),
            Err(OwnedSemanticMapLookupFinishRejection::Projection(
                OwnedSemanticResultProjectionRejection::Detach(_)
            ))
        ));
        assert!(nested_lookup.retained.is_some());
        assert!(nested_probe.upgrade().is_some());
        let nested_owned = match nested_lookup.finish_owned(&left, &lease) {
            Ok(Some(owned)) => owned,
            _ => panic!("retry lost the retained nested Store source"),
        };
        drop(nested_owned);
        assert!(nested_probe.upgrade().is_none());
        retained
    };
    drop(schedule);
    assert_eq!(retained.as_portable_small(), Some(20));
    assert!(left_probe.upgrade().is_none());
    assert!(right_probe.upgrade().is_none());
}

#[test]
fn owned_semantic_nested_result_preserves_source_on_failure_and_retires() {
    use super::super::term_domain::TermDomainOwner;

    let vm = VmIdentityDomain::new();
    let (_domain, lease) = TermDomainOwner::from_runtime_claim(vm.clone());
    let (_foreign_domain, foreign_lease) =
        TermDomainOwner::from_runtime_claim(VmIdentityDomain::new());
    let store = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(vm, vec![(small(1), small(10))]).unwrap(),
    );
    let probe = Arc::downgrade(&store);
    let retained = OwnedSemanticRetainedMapValue::Nested(PersistentNestedStoreEdge::from_shared(
        Arc::clone(&store),
    ));
    drop(store);
    let retained = match retained.into_owned(&foreign_lease) {
        Err((retained, OwnedSemanticResultProjectionRejection::Detach(_))) => retained,
        _ => panic!("foreign result projection must preserve its exact Store edge"),
    };
    assert!(probe.upgrade().is_some());
    let owned = match retained.into_owned(&lease) {
        Ok(owned) => owned,
        Err(_) => panic!("same-VM nested result projection must succeed"),
    };
    assert!(probe.upgrade().is_some());
    drop(owned);
    assert!(probe.upgrade().is_none());
}

#[test]
fn owned_semantic_nested_store_order_retains_cross_backing_source() {
    let domains = TestDomains::new();
    let (source_root, source_probe) = domains.flat_map_of_small_pairs(&[(1, 10)]);
    let PersistentMapPairRoot::Fragment(source_root) = source_root.into_map_pair_root() else {
        panic!("fixture lost its Fragment root");
    };
    let mut source =
        OwnedSemanticMapDiscovery::new(OwnedTerm::from_persistent_map_pair_fragment(source_root));
    loop {
        match source.resume(1).unwrap() {
            OwnedSemanticMapDiscoveryProgress::Pending { .. } => {}
            OwnedSemanticMapDiscoveryProgress::NeedCapacity { required, .. } => {
                source.reserve_capacity(required).unwrap();
            }
            OwnedSemanticMapDiscoveryProgress::Ready { .. } => break,
        }
    }

    let (foreign_fragment, foreign_probe) = domains.flat_map_of_small_pairs(&[(2, 20)]);
    let leaf = PersistentMapStore::from_hamt_pairs_last_wins(
        domains.vm.clone(),
        vec![(small(4), small(40))],
    )
    .unwrap()
    .into_nested_root(&domains.vm)
    .unwrap();
    let outer = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(small(1), foreign_fragment), (small(3), leaf)],
        )
        .unwrap(),
    );
    source.opaque_maps.push(OwnedSemanticOpaqueMap {
        locus: source.maps[0],
        store: outer,
    });

    let mut nested = OwnedSemanticNestedStoreDiscovery::new(&source).unwrap();
    loop {
        match nested.resume(&source, 1).unwrap() {
            OwnedSemanticNestedStoreProgress::Pending { work_charged: 1 } => {}
            OwnedSemanticNestedStoreProgress::NeedCapacity { required, .. } => {
                nested.reserve_capacity(required).unwrap();
            }
            OwnedSemanticNestedStoreProgress::Ready { .. } => break,
            _ => panic!("nested Store discovery exceeded its one-step budget"),
        }
    }
    assert_eq!(nested.stores.len(), 2);
    assert_eq!(nested.fragment_roots.len(), 1);
    let mut foreign = OwnedSemanticForeignFragmentDiscovery::new(&nested).unwrap();
    loop {
        match foreign.resume(&nested, 1).unwrap() {
            OwnedSemanticForeignFragmentProgress::Pending { work_charged: 1 } => {}
            OwnedSemanticForeignFragmentProgress::NeedCapacity {
                required_sources,
                required_indices,
                ..
            } => foreign
                .reserve_capacity(required_sources, required_indices)
                .unwrap(),
            OwnedSemanticForeignFragmentProgress::NeedMapCapacity {
                source, required, ..
            } => foreign.reserve_map_capacity(source, required).unwrap(),
            OwnedSemanticForeignFragmentProgress::Ready { .. } => break,
            _ => panic!("foreign Fragment discovery exceeded its one-step budget"),
        }
    }
    assert_eq!(foreign.sources.len(), 1);
    assert_eq!(foreign.sources[0].maps.len(), 1);
    let exposed = Arc::new(PersistentMapStore::new_hamt_dynamic(domains.vm.clone()));
    let exposed_locus = foreign.sources[0].maps[0];
    foreign.sources[0].opaque_maps.push(OwnedSemanticOpaqueMap {
        locus: exposed_locus,
        store: exposed,
    });
    loop {
        match foreign.feed_opaque_stores(&mut nested, 1).unwrap() {
            OwnedSemanticForeignOpaqueProgress::Pending { work_charged: 1 } => {}
            OwnedSemanticForeignOpaqueProgress::Ready { .. } => break,
            _ => panic!("foreign opaque feed exceeded its one-step budget"),
        }
    }
    assert!(!nested.complete);
    loop {
        match nested.resume(&source, 1).unwrap() {
            OwnedSemanticNestedStoreProgress::Pending { work_charged: 1 } => {}
            OwnedSemanticNestedStoreProgress::NeedCapacity { required, .. } => {
                nested.reserve_capacity(required).unwrap();
            }
            OwnedSemanticNestedStoreProgress::Ready { .. } => break,
            _ => panic!("resumed Store census exceeded its one-step budget"),
        }
    }
    assert_eq!(nested.stores.len(), 3);
    drop(foreign);
    let mut builder = OwnedSemanticNestedStoreOrderBuilder::new(nested).unwrap();
    loop {
        match builder.resume(1).unwrap() {
            OwnedSemanticNestedStoreOrderProgress::Pending { work_charged: 1 } => {}
            OwnedSemanticNestedStoreOrderProgress::NeedCapacity { required, .. } => {
                builder.reserve_capacity(required).unwrap();
            }
            OwnedSemanticNestedStoreOrderProgress::Ready { .. } => break,
            _ => panic!("nested Store order exceeded its one-step budget"),
        }
    }
    assert_eq!(builder.orders.len(), 3);
    assert_eq!(builder.order_indices.len(), 3);
    assert_eq!(builder.order_indices[0..2], [0, 1]);
    assert_eq!(builder.order_indices[2], 0);
    let mut sorter = OwnedSemanticNestedStoreSorter::new(builder).unwrap();
    let mut comparator = OwnedSemanticNestedStoreSortComparator::new();
    loop {
        match sorter.resume(1).unwrap() {
            OwnedSemanticNestedStoreSortProgress::Pending { work_charged: 1 } => {}
            OwnedSemanticNestedStoreSortProgress::NeedDependencyCapacity { required, .. } => {
                sorter.reserve_dependency_capacity(required).unwrap()
            }
            OwnedSemanticNestedStoreSortProgress::NeedDependencyGraphCapacity {
                required_ranges,
                required_edges,
                ..
            } => sorter
                .reserve_dependency_graph_capacity(required_ranges, required_edges)
                .unwrap(),
            OwnedSemanticNestedStoreSortProgress::NeedFragmentDependencyCapacity {
                required,
                ..
            } => sorter
                .reserve_fragment_dependency_capacity(required)
                .unwrap(),
            OwnedSemanticNestedStoreSortProgress::NeedCapacity {
                required_scratch, ..
            } => sorter.reserve_scratch(required_scratch).unwrap(),
            OwnedSemanticNestedStoreSortProgress::Compare { .. } => loop {
                match comparator.resume(&mut sorter, 1).unwrap() {
                    OwnedSemanticNestedStoreCompareProgress::Pending { work_charged: 1 } => {}
                    OwnedSemanticNestedStoreCompareProgress::NeedCapacity {
                        required_tasks,
                        required_seen,
                        ..
                    } => comparator
                        .reserve_capacity(required_tasks, required_seen)
                        .unwrap(),
                    OwnedSemanticNestedStoreCompareProgress::Ready { .. } => break,
                    _ => panic!("Store key comparison exceeded its one-step budget"),
                }
            },
            OwnedSemanticNestedStoreSortProgress::Ready { .. } => break,
            _ => panic!("nested Store sort exceeded its one-step budget"),
        }
    }
    let order = sorter.builder.orders[0];
    let store = &sorter.builder.discovery.stores[0];
    let first = store
        .map
        .entry_from_checkpoint(
            sorter.builder.discovery.entry_checkpoints
                [order.checkpoint_start + sorter.builder.order_indices[0]],
        )
        .unwrap();
    let second = store
        .map
        .entry_from_checkpoint(
            sorter.builder.discovery.entry_checkpoints
                [order.checkpoint_start + sorter.builder.order_indices[1]],
        )
        .unwrap();
    let mut workspace = PersistentSemanticWorkspace::default();
    assert_eq!(
        workspace.compare_roots(first.key(), second.key()).unwrap(),
        Ordering::Less
    );
    drop(sorter);
    drop(source);
    assert!(source_probe.upgrade().is_none());
    assert!(foreign_probe.upgrade().is_none());
}

#[test]
fn owned_semantic_structural_map_sort_resumes_without_losing_source() {
    let domains = TestDomains::new();
    let proof = execution_word_proof();
    let (root, retired) = domains.root(
        vec![
            proof.fragment_header(ObjectKind::FlatMap, 5).unwrap(),
            FragmentStorageWord::from_region_set_scalar(3),
            proof.fragment_local(
                FragmentReferenceKind::Boxed,
                SegmentId::new(1).unwrap(),
                WordOffset::new(6).unwrap(),
            ),
            proof.fragment_small(30).unwrap(),
            proof.fragment_small(10).unwrap(),
            proof.fragment_small(20).unwrap(),
            proof.fragment_header(ObjectKind::Tuple, 3).unwrap(),
            proof.fragment_small(3).unwrap(),
            proof.fragment_small(1).unwrap(),
            proof.fragment_small(2).unwrap(),
        ],
        vec![
            proof.fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::FlatMap),
            proof.fragment_object_start(WordOffset::new(6).unwrap(), FragmentObjectShape::Tuple),
        ],
        FragmentRootShape::Boxed,
    );
    let PersistentMapPairRoot::Fragment(root) = root.into_map_pair_root() else {
        panic!("fixture lost its Fragment root");
    };
    let owned = OwnedTerm::from_persistent_map_pair_fragment(root);
    let mut discovery = OwnedSemanticMapDiscovery::new(owned);
    loop {
        match discovery.resume(1).unwrap() {
            OwnedSemanticMapDiscoveryProgress::Pending { .. } => {}
            OwnedSemanticMapDiscoveryProgress::NeedCapacity { required, .. } => {
                discovery.reserve_capacity(required).unwrap();
            }
            OwnedSemanticMapDiscoveryProgress::Ready { .. } => break,
        }
    }
    let mut builder = OwnedSemanticMapOrderBuilder::new(discovery).unwrap();
    loop {
        match builder.resume(1).unwrap() {
            OwnedSemanticMapOrderProgress::Pending { .. } => {}
            OwnedSemanticMapOrderProgress::NeedCapacity { required, .. } => {
                builder.reserve_capacity(required).unwrap();
            }
            OwnedSemanticMapOrderProgress::Ready { .. } => break,
        }
    }
    let mut sorter = OwnedSemanticMapSorter::new(builder).unwrap();
    let mut comparator = OwnedSemanticMapSortComparator::new();
    let mut comparisons = 0;
    for _ in 0..256 {
        match sorter.resume(1).unwrap() {
            OwnedSemanticMapSortProgress::Pending { .. } => {}
            OwnedSemanticMapSortProgress::NeedCapacity {
                required_scratch, ..
            } => sorter.reserve_scratch(required_scratch).unwrap(),
            OwnedSemanticMapSortProgress::Compare { .. } => loop {
                match comparator.resume(&mut sorter, 1).unwrap() {
                    OwnedSemanticMapCompareProgress::Pending { .. } => {}
                    OwnedSemanticMapCompareProgress::NeedCapacity {
                        required_tasks,
                        required_seen,
                        ..
                    } => comparator
                        .reserve_capacity(required_tasks, required_seen)
                        .unwrap(),
                    OwnedSemanticMapCompareProgress::Ready { .. } => {
                        comparisons += 1;
                        break;
                    }
                }
            },
            OwnedSemanticMapSortProgress::Ready { .. } => {
                assert!(comparisons > 0);
                assert_eq!(sorter.builder.pair_indices, vec![1, 2, 0]);
                assert_eq!(sorter.builder.loader_pair_indices, vec![1, 2, 0]);
                assert!(retired.upgrade().is_some());
                drop(sorter.into_source());
                assert!(retired.upgrade().is_none());
                return;
            }
        }
    }
    panic!("bounded map sort did not finish");
}

#[test]
fn owned_semantic_fragment_slot_sorts_with_opaque_store_present() {
    let domains = TestDomains::new();
    let (root, retired) = domains.flat_map_of_small_pairs(&[(2, 20), (1, 10)]);
    let PersistentMapPairRoot::Fragment(root) = root.into_map_pair_root() else {
        panic!("fixture lost its Fragment root");
    };
    let mut discovery =
        OwnedSemanticMapDiscovery::new(OwnedTerm::from_persistent_map_pair_fragment(root));
    loop {
        match discovery.resume(1).unwrap() {
            OwnedSemanticMapDiscoveryProgress::Pending { .. } => {}
            OwnedSemanticMapDiscoveryProgress::NeedCapacity { required, .. } => {
                discovery.reserve_capacity(required).unwrap();
            }
            OwnedSemanticMapDiscoveryProgress::Ready { .. } => break,
        }
    }
    discovery.opaque_maps.push(OwnedSemanticOpaqueMap {
        locus: discovery.maps[0],
        store: Arc::new(PersistentMapStore::new_hamt_dynamic(domains.vm.clone())),
    });
    let mut slot = OwnedSemanticFragmentScheduleSlot::new(discovery).unwrap();
    loop {
        match slot.resume(1).unwrap() {
            OwnedSemanticFragmentScheduleProgress::Pending { work_charged: 1 } => {}
            OwnedSemanticFragmentScheduleProgress::NeedOrderCapacity { required, .. } => {
                slot.reserve_order_capacity(required).unwrap();
            }
            OwnedSemanticFragmentScheduleProgress::NeedScratch { required, .. } => {
                slot.reserve_scratch(required).unwrap();
            }
            OwnedSemanticFragmentScheduleProgress::NeedPairCapacity {
                required_tasks,
                required_seen,
                ..
            } => slot
                .reserve_pair_capacity(required_tasks, required_seen)
                .unwrap(),
            OwnedSemanticFragmentScheduleProgress::Ready { .. } => break,
            _ => panic!("Fragment slot exceeded its one-step budget"),
        }
    }
    assert_eq!(slot.sorter().unwrap().builder.pair_indices, [1, 0]);
    assert!(retired.upgrade().is_some());
    drop(slot.into_sorter().ok().unwrap().into_source());
    assert!(retired.upgrade().is_none());
}

#[test]
fn shared_persistent_value_source_refuses_independent_admission() {
    let domains = TestDomains::new();
    let (root, backing) = domains.tuple_of_smalls(&[7, 8]);
    let PersistentMapPairRoot::Fragment(root) = root.into_map_pair_root() else {
        panic!("the tuple fixture retains its original Fragment");
    };
    let value = PersistentRoot::from_persistent_term_value(
        root,
        core::num::NonZeroUsize::new(6),
        small(0),
        None,
    );
    let retained = value.clone();
    assert!(value.same_storage(&retained));
    assert_eq!(value.fragment_backing_strong_count(), Some(1));

    let original = PersistentMapStore::new_dynamic(domains.vm.clone());
    let failure = match original.scope(&domains.vm).unwrap().put(small(1), value) {
        Err(failure) => failure,
        Ok(_) => panic!("an outer source alias cannot authorize independent admission"),
    };
    let (cause, key, value) = failure.into_parts();
    assert_eq!(cause, PersistentMapRejection::AliasedIndependentCohorts);
    assert!(original.is_empty());
    assert!(value.same_storage(&retained));
    assert!(backing.upgrade().is_some());

    drop(retained);
    let mutation = original
        .scope(&domains.vm)
        .unwrap()
        .put(key, value)
        .unwrap();
    assert_eq!(mutation.store.len(), 1);
    assert_eq!(
        mutation
            .store
            .observe()
            .unwrap()
            .table_value_source_requested_bytes,
        u64::try_from(
            size_of::<super::super::persistent_map::PersistentTermValueSource>()
                + size_of::<super::super::persistent_map::PersistentTermValuePublication>()
        )
        .unwrap(),
    );
    let retained = mutation.store.persistent_term_clone_version();
    drop(mutation);
    assert!(backing.upgrade().is_some());
    drop(retained);
    assert!(backing.upgrade().is_none());
}

struct TestDomains {
    vm: VmIdentityDomain,
    _manifest_owner: ExternalManifestVmOwner,
    _manifest_domain: ExternalManifestDomain,
    _fragment_owner: FragmentVmOwner,
    fragment_domain: FragmentVmDomain,
}

impl TestDomains {
    fn new() -> Self {
        let vm = VmIdentityDomain::new();
        let (manifest_owner, manifest_domain) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
        let (fragment_owner, fragment_domain) =
            FragmentVmOwner::new(vm.clone(), manifest_domain.clone()).unwrap();
        Self {
            vm,
            _manifest_owner: manifest_owner,
            _manifest_domain: manifest_domain,
            _fragment_owner: fragment_owner,
            fragment_domain,
        }
    }

    fn root(
        &self,
        words: Vec<FragmentStorageWord>,
        starts: Vec<FragmentObjectStart>,
        root_shape: FragmentRootShape,
    ) -> (PersistentRoot, Weak<()>) {
        self.root_at_offset(words, starts, root_shape, 0)
    }

    fn root_at_offset(
        &self,
        words: Vec<FragmentStorageWord>,
        starts: Vec<FragmentObjectStart>,
        root_shape: FragmentRootShape,
        root_offset: usize,
    ) -> (PersistentRoot, Weak<()>) {
        let manifest = self.fragment_domain.empty_local_manifest().unwrap();
        self.root_with_manifest_at_offset(words, starts, root_shape, manifest, root_offset)
    }

    fn root_with_manifest(
        &self,
        words: Vec<FragmentStorageWord>,
        starts: Vec<FragmentObjectStart>,
        root_shape: FragmentRootShape,
        manifest: super::super::fragment_lifecycle::LocalFragmentManifest,
    ) -> (PersistentRoot, Weak<()>) {
        self.root_with_manifest_at_offset(words, starts, root_shape, manifest, 0)
    }

    fn root_with_manifest_at_offset(
        &self,
        words: Vec<FragmentStorageWord>,
        starts: Vec<FragmentObjectStart>,
        root_shape: FragmentRootShape,
        manifest: super::super::fragment_lifecycle::LocalFragmentManifest,
        root_offset: usize,
    ) -> (PersistentRoot, Weak<()>) {
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let extent = WordCount::new(u64::try_from(words.len()).unwrap()).unwrap();
        let structural: StructuralFragmentSegment =
            proof.structural_fragment_segment(segment, extent, words, starts);
        let root: FragmentRootLocation = proof.fragment_root_location(
            root_shape,
            segment,
            WordOffset::new(u64::try_from(root_offset).unwrap()).unwrap(),
        );
        let mut candidate = proof.fragment_storage_seal_candidate(vec![structural], vec![root]);
        let drop_probe = Arc::new(());
        let weak = Arc::downgrade(&drop_probe);
        candidate.install_drop_probe(drop_probe);
        let (storage, _) = candidate.seal().unwrap().into_parts();
        let shared = self
            .fragment_domain
            .begin_local(storage, manifest)
            .unwrap()
            .seal()
            .unwrap()
            .into_shared()
            .unwrap();
        let group = shared.publish_roots().unwrap();
        drop(shared);
        let root = PersistentRoot::from_fragment_group(group, 0).unwrap();
        (root, weak)
    }

    fn module_literal_roots_in_one_fragment(
        &self,
        words: Vec<FragmentStorageWord>,
        starts: Vec<FragmentObjectStart>,
        roots: &[(FragmentRootShape, usize)],
    ) -> Vec<PersistentRoot> {
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let extent = WordCount::new(u64::try_from(words.len()).unwrap()).unwrap();
        let structural = proof.structural_fragment_segment(segment, extent, words, starts);
        let root_locations = roots
            .iter()
            .map(|(shape, offset)| {
                proof.fragment_root_location(
                    *shape,
                    segment,
                    WordOffset::new(u64::try_from(*offset).unwrap()).unwrap(),
                )
            })
            .collect();
        let candidate = proof.fragment_storage_seal_candidate(vec![structural], root_locations);
        let (storage, _) = candidate.seal().unwrap().into_parts();
        let shared = self
            .fragment_domain
            .begin_local(
                storage,
                self.fragment_domain.empty_local_manifest().unwrap(),
            )
            .unwrap()
            .seal()
            .unwrap()
            .into_shared()
            .unwrap();
        shared
            .publish_roots()
            .unwrap()
            .into_roots()
            .into_iter()
            .map(PersistentRoot::from_module_literal_fragment)
            .collect()
    }

    fn module_literal_nested_map_building(
        &self,
    ) -> (
        LocalFragmentBuilding,
        ResolvedFragmentRoot,
        ResolvedFragmentRoot,
        ResolvedFragmentRoot,
    ) {
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let keys = (0_i64..33).collect::<Vec<_>>();
        let layout = small_hamt_layout(&self.vm, &keys);
        let nested_offset = layout.physical_words + 2;
        let leaf_offset = nested_offset + 4;
        let pairs = keys
            .iter()
            .copied()
            .map(|key| {
                (
                    key,
                    if key == 0 {
                        proof.fragment_local(
                            FragmentReferenceKind::Boxed,
                            segment,
                            WordOffset::new(u64::try_from(nested_offset).unwrap()).unwrap(),
                        )
                    } else {
                        proof.fragment_small(100 + key).unwrap()
                    },
                )
            })
            .collect::<Vec<_>>();
        let (mut words, mut starts, head_offset) =
            encode_test_fragment_hamt_map(&proof, segment, &pairs, &layout);
        debug_assert_eq!(head_offset, layout.head_offset);
        starts.extend([
            proof.fragment_object_start(
                WordOffset::new(u64::try_from(layout.physical_words).unwrap()).unwrap(),
                FragmentObjectShape::Tuple,
            ),
            proof.fragment_object_start(
                WordOffset::new(u64::try_from(nested_offset).unwrap()).unwrap(),
                FragmentObjectShape::FlatMap,
            ),
            proof.fragment_object_start(
                WordOffset::new(u64::try_from(leaf_offset).unwrap()).unwrap(),
                FragmentObjectShape::Tuple,
            ),
        ]);
        words.extend([
            proof.fragment_header(ObjectKind::Tuple, 1).unwrap(),
            proof.fragment_small(91).unwrap(),
            proof.fragment_header(ObjectKind::FlatMap, 3).unwrap(),
            FragmentStorageWord::from_region_set_scalar(1),
            proof.fragment_local(
                FragmentReferenceKind::Boxed,
                segment,
                WordOffset::new(u64::try_from(layout.physical_words).unwrap()).unwrap(),
            ),
            proof.fragment_local(
                FragmentReferenceKind::Boxed,
                segment,
                WordOffset::new(u64::try_from(leaf_offset).unwrap()).unwrap(),
            ),
            proof.fragment_header(ObjectKind::Tuple, 0).unwrap(),
        ]);
        let extent = WordCount::new(u64::try_from(words.len()).unwrap()).unwrap();
        let structural = proof.structural_fragment_segment(segment, extent, words, starts);
        let roots = vec![
            proof.fragment_root_location(
                FragmentRootShape::Boxed,
                segment,
                WordOffset::new(u64::try_from(head_offset).unwrap()).unwrap(),
            ),
            proof.fragment_root_location(
                FragmentRootShape::Boxed,
                segment,
                WordOffset::new(u64::try_from(nested_offset).unwrap()).unwrap(),
            ),
            proof.fragment_root_location(
                FragmentRootShape::Boxed,
                segment,
                WordOffset::new(u64::try_from(leaf_offset).unwrap()).unwrap(),
            ),
        ];
        let candidate = proof.fragment_storage_seal_candidate(vec![structural], roots);
        let (storage, _) = candidate.seal().unwrap().into_parts();
        let building = self
            .fragment_domain
            .begin_local(
                storage,
                self.fragment_domain.empty_local_manifest().unwrap(),
            )
            .unwrap();
        let top = building.module_literal_resolve_root(0).unwrap();
        let nested = building.module_literal_resolve_root(1).unwrap();
        let leaf = building.module_literal_resolve_root(2).unwrap();
        (building, top, nested, leaf)
    }

    fn leased_binary(
        &self,
        storage: BinaryStorage,
        kind: ObjectKind,
        bit_len: u64,
        bit_start: u64,
    ) -> (PersistentRoot, Weak<()>) {
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let shape = match kind {
            ObjectKind::Binary => FragmentObjectShape::Binary,
            ObjectKind::BitBinary => FragmentObjectShape::BitBinary,
            _ => panic!("leased binary fixture requires a binary family"),
        };
        let source = self
            .fragment_domain
            .begin_binary_source(storage)
            .unwrap_or_else(|_| panic!("fixture binary owner must capture"));
        let mut manifest = self.fragment_domain.begin_manifest().unwrap();
        let id = manifest
            .acquire(&source, segment, WordOffset::new(4).unwrap())
            .unwrap();
        drop(source);
        let structural = proof.structural_fragment_segment(
            segment,
            WordCount::new(5).unwrap(),
            vec![
                proof.fragment_header(kind, 4).unwrap(),
                proof.fragment_bigint_limb(super::super::BINARY_WINDOW_LEASED),
                proof.fragment_bigint_limb(bit_len),
                proof.fragment_bigint_limb(bit_start),
                proof.fragment_bigint_limb(u64::from(id.get().get())),
            ],
            vec![proof.fragment_object_start(WordOffset::new(0).unwrap(), shape)],
        );
        let root = proof.fragment_root_location(
            FragmentRootShape::Boxed,
            segment,
            WordOffset::new(0).unwrap(),
        );
        let mut candidate = proof.fragment_storage_seal_candidate(vec![structural], vec![root]);
        let drop_probe = Arc::new(());
        let weak = Arc::downgrade(&drop_probe);
        candidate.install_drop_probe(drop_probe);
        let (storage, _) = candidate.seal().unwrap().into_parts();
        let shared = self
            .fragment_domain
            .begin_local(storage, manifest.seal())
            .unwrap()
            .seal()
            .unwrap()
            .into_shared()
            .unwrap();
        let group = shared.publish_roots().unwrap();
        drop(shared);
        (PersistentRoot::from_fragment_group(group, 0).unwrap(), weak)
    }

    fn inline_binary(&self, bytes: &[u8], bit_len: u64) -> (PersistentRoot, Weak<()>) {
        let proof = execution_word_proof();
        let kind = if bit_len.is_multiple_of(8) {
            ObjectKind::Binary
        } else {
            ObjectKind::BitBinary
        };
        let shape = if bit_len.is_multiple_of(8) {
            FragmentObjectShape::Binary
        } else {
            FragmentObjectShape::BitBinary
        };
        let word_count = usize::try_from(bit_len.div_ceil(64)).unwrap();
        let mut words = vec![
            proof
                .fragment_header(kind, u64::try_from(word_count + 2).unwrap())
                .unwrap(),
            proof.fragment_bigint_limb(super::super::BINARY_WINDOW_INLINE),
            proof.fragment_bigint_limb(bit_len),
        ];
        for word_index in 0..word_count {
            let mut word = 0_u64;
            for offset in 0..64_u64 {
                let index = u64::try_from(word_index).unwrap() * 64 + offset;
                if index >= bit_len {
                    break;
                }
                let byte = bytes[usize::try_from(index / 8).unwrap()];
                let bit = u64::from((byte >> (7 - (index % 8))) & 1);
                word |= bit << (63 - offset);
            }
            words.push(proof.fragment_bigint_limb(word));
        }
        self.root(
            words,
            vec![proof.fragment_object_start(WordOffset::new(0).unwrap(), shape)],
            FragmentRootShape::Boxed,
        )
    }

    fn resource(&self, resource: ResourceRef) -> (PersistentRoot, Weak<()>) {
        let proof = execution_word_proof();
        self.resource_graph(
            resource,
            vec![
                proof.fragment_header(ObjectKind::Resource, 1).unwrap(),
                proof.fragment_bigint_limb(0),
            ],
            vec![
                proof.fragment_object_start(
                    WordOffset::new(0).unwrap(),
                    FragmentObjectShape::Resource,
                ),
            ],
            FragmentRootShape::Boxed,
            1,
        )
    }

    fn magic_ref(&self, identity: crate::Ref, payload: MagicPayload) -> (PersistentRoot, Weak<()>) {
        let proof = execution_word_proof();
        self.magic_graph(
            identity,
            payload,
            vec![
                proof.fragment_header(ObjectKind::MagicRef, 1).unwrap(),
                proof.fragment_bigint_limb(0),
            ],
            vec![
                proof.fragment_object_start(
                    WordOffset::new(0).unwrap(),
                    FragmentObjectShape::MagicRef,
                ),
            ],
            FragmentRootShape::Boxed,
            1,
        )
    }

    fn magic_graph(
        &self,
        identity: crate::Ref,
        payload: MagicPayload,
        mut words: Vec<FragmentStorageWord>,
        starts: Vec<FragmentObjectStart>,
        root_shape: FragmentRootShape,
        magic_payload_offset: u64,
    ) -> (PersistentRoot, Weak<()>) {
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let source = self
            .fragment_domain
            .begin_magic_source(identity, payload)
            .unwrap_or_else(|_| panic!("fixture MagicRef owner must capture"));
        let mut manifest = self.fragment_domain.begin_manifest().unwrap();
        let id = manifest
            .acquire_magic(
                &source,
                segment,
                WordOffset::new(magic_payload_offset).unwrap(),
            )
            .unwrap();
        drop(source);
        words[usize::try_from(magic_payload_offset).unwrap()] =
            proof.fragment_lease_id(id.get()).unwrap();
        let structural = proof.structural_fragment_segment(
            segment,
            WordCount::new(u64::try_from(words.len()).unwrap()).unwrap(),
            words,
            starts,
        );
        let root = proof.fragment_root_location(root_shape, segment, WordOffset::new(0).unwrap());
        let mut candidate = proof.fragment_storage_seal_candidate(vec![structural], vec![root]);
        let drop_probe = Arc::new(());
        let weak = Arc::downgrade(&drop_probe);
        candidate.install_drop_probe(drop_probe);
        let (storage, _) = candidate.seal().unwrap().into_parts();
        let shared = self
            .fragment_domain
            .begin_local(storage, manifest.seal())
            .unwrap()
            .seal()
            .unwrap()
            .into_shared()
            .unwrap();
        let group = shared.publish_roots().unwrap();
        drop(shared);
        (PersistentRoot::from_fragment_group(group, 0).unwrap(), weak)
    }

    fn tuple_with_magic_ref(
        &self,
        identity: crate::Ref,
        payload: MagicPayload,
    ) -> (PersistentRoot, Weak<()>) {
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        self.magic_graph(
            identity,
            payload,
            vec![
                proof.fragment_header(ObjectKind::Tuple, 1).unwrap(),
                proof.fragment_local(
                    FragmentReferenceKind::Boxed,
                    segment,
                    WordOffset::new(2).unwrap(),
                ),
                proof.fragment_header(ObjectKind::MagicRef, 1).unwrap(),
                proof.fragment_bigint_limb(0),
            ],
            vec![
                proof
                    .fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Tuple),
                proof.fragment_object_start(
                    WordOffset::new(2).unwrap(),
                    FragmentObjectShape::MagicRef,
                ),
            ],
            FragmentRootShape::Boxed,
            3,
        )
    }

    fn cons_with_magic_ref(
        &self,
        identity: crate::Ref,
        payload: MagicPayload,
    ) -> (PersistentRoot, Weak<()>) {
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        self.magic_graph(
            identity,
            payload,
            vec![
                proof.fragment_local(
                    FragmentReferenceKind::Boxed,
                    segment,
                    WordOffset::new(2).unwrap(),
                ),
                proof.fragment_nil(),
                proof.fragment_header(ObjectKind::MagicRef, 1).unwrap(),
                proof.fragment_bigint_limb(0),
            ],
            vec![
                proof.fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Cons),
                proof.fragment_object_start(
                    WordOffset::new(2).unwrap(),
                    FragmentObjectShape::MagicRef,
                ),
            ],
            FragmentRootShape::Cons,
            3,
        )
    }

    fn native_record_with_magic_ref(
        &self,
        identity: crate::Ref,
        payload: MagicPayload,
    ) -> (PersistentRoot, Weak<()>) {
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let module = atom_registry::intern_atom(&Atom::known("magic_record_module"));
        let name = atom_registry::intern_atom(&Atom::known("magic_record"));
        let field = atom_registry::intern_atom(&Atom::known("magic"));
        let mut words = Vec::new();
        let mut starts = Vec::new();
        proof.append_native_record_fixture(
            segment,
            &mut words,
            &mut starts,
            module.index(),
            name.index(),
            true,
            &[(
                field.index(),
                proof.fragment_local(
                    FragmentReferenceKind::Boxed,
                    segment,
                    WordOffset::new(12).unwrap(),
                ),
            )],
        );
        words.extend([
            proof.fragment_header(ObjectKind::MagicRef, 1).unwrap(),
            proof.fragment_bigint_limb(0),
        ]);
        starts.push(
            proof
                .fragment_object_start(WordOffset::new(12).unwrap(), FragmentObjectShape::MagicRef),
        );
        self.magic_graph(
            identity,
            payload,
            words,
            starts,
            FragmentRootShape::Boxed,
            13,
        )
    }

    fn resource_graph(
        &self,
        resource: ResourceRef,
        mut words: Vec<FragmentStorageWord>,
        starts: Vec<FragmentObjectStart>,
        root_shape: FragmentRootShape,
        resource_payload_offset: u64,
    ) -> (PersistentRoot, Weak<()>) {
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let source = self
            .fragment_domain
            .begin_resource_source(resource)
            .unwrap_or_else(|_| panic!("fixture Resource owner must capture"));
        let mut manifest = self.fragment_domain.begin_manifest().unwrap();
        let id = manifest
            .acquire_resource(
                &source,
                segment,
                WordOffset::new(resource_payload_offset).unwrap(),
            )
            .unwrap();
        drop(source);
        words[usize::try_from(resource_payload_offset).unwrap()] =
            proof.fragment_lease_id(id.get()).unwrap();
        let structural = proof.structural_fragment_segment(
            segment,
            WordCount::new(u64::try_from(words.len()).unwrap()).unwrap(),
            words,
            starts,
        );
        let root = proof.fragment_root_location(root_shape, segment, WordOffset::new(0).unwrap());
        let mut candidate = proof.fragment_storage_seal_candidate(vec![structural], vec![root]);
        let drop_probe = Arc::new(());
        let weak = Arc::downgrade(&drop_probe);
        candidate.install_drop_probe(drop_probe);
        let (storage, _) = candidate.seal().unwrap().into_parts();
        let shared = self
            .fragment_domain
            .begin_local(storage, manifest.seal())
            .unwrap()
            .seal()
            .unwrap()
            .into_shared()
            .unwrap();
        let group = shared.publish_roots().unwrap();
        drop(shared);
        (PersistentRoot::from_fragment_group(group, 0).unwrap(), weak)
    }

    fn tuple_of_smalls(&self, values: &[i64]) -> (PersistentRoot, Weak<()>) {
        let proof = execution_word_proof();
        let mut words = vec![
            proof
                .fragment_header(ObjectKind::Tuple, u64::try_from(values.len()).unwrap())
                .unwrap(),
        ];
        words.extend(
            values
                .iter()
                .map(|value| proof.fragment_small(*value).unwrap()),
        );
        self.root(
            words,
            vec![
                proof
                    .fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Tuple),
            ],
            FragmentRootShape::Boxed,
        )
    }

    fn flat_map_of_small_pairs(&self, pairs: &[(i64, i64)]) -> (PersistentRoot, Weak<()>) {
        self.structural_map_of_small_pairs(FragmentObjectShape::FlatMap, pairs)
    }

    fn hamt_map_of_small_pairs(&self, pairs: &[(i64, i64)]) -> (PersistentRoot, Weak<()>) {
        self.structural_map_of_small_pairs(FragmentObjectShape::HamtMap, pairs)
    }

    fn opaque_store_map(&self, store: Arc<PersistentMapStore>) -> (PersistentRoot, Weak<()>) {
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let manifest = self
            .fragment_domain
            .region_set_detach_manifest(
                vec![super::super::fragment_lifecycle::RegionSetDetachBinaryManifestEntry::persistent_map(
                    store,
                    segment,
                    WordOffset::new(2).unwrap(),
                )]
                .into_boxed_slice(),
            )
            .unwrap();
        self.root_with_manifest(
            vec![
                proof.fragment_header(ObjectKind::HamtMap, 2).unwrap(),
                proof.fragment_bigint_limb(
                    super::super::structural_fragment::FRAGMENT_PERSISTENT_MAP_MARKER,
                ),
                proof.fragment_bigint_limb(1),
            ],
            vec![
                proof.fragment_object_start(
                    WordOffset::new(0).unwrap(),
                    FragmentObjectShape::HamtMap,
                ),
            ],
            FragmentRootShape::Boxed,
            manifest,
        )
    }

    fn structural_map_of_small_pairs(
        &self,
        shape: FragmentObjectShape,
        pairs: &[(i64, i64)],
    ) -> (PersistentRoot, Weak<()>) {
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let kind = match shape {
            FragmentObjectShape::FlatMap => ObjectKind::FlatMap,
            FragmentObjectShape::HamtMap => ObjectKind::HamtMap,
            _ => panic!("structural map fixture requires a map shape"),
        };
        if kind == ObjectKind::HamtMap {
            let entries = pairs
                .iter()
                .map(|(key, value)| (*key, proof.fragment_small(*value).unwrap()))
                .collect::<Vec<_>>();
            let keys = pairs.iter().map(|(key, _)| *key).collect::<Vec<_>>();
            let layout = small_hamt_layout(&self.vm, &keys);
            let (words, starts, root_offset) =
                encode_test_fragment_hamt_map(&proof, segment, &entries, &layout);
            return self.root_at_offset(words, starts, FragmentRootShape::Boxed, root_offset);
        }
        let mut starts = Vec::new();
        let mut words = Vec::new();
        if kind == ObjectKind::FlatMap {
            let key_tuple_offset = pairs.len().checked_add(3).unwrap();
            starts.push(
                proof.fragment_object_start(
                    WordOffset::new(0).unwrap(),
                    FragmentObjectShape::FlatMap,
                ),
            );
            words.extend([
                proof
                    .fragment_header(
                        ObjectKind::FlatMap,
                        u64::try_from(pairs.len().checked_add(2).unwrap()).unwrap(),
                    )
                    .unwrap(),
                FragmentStorageWord::from_region_set_scalar(u64::try_from(pairs.len()).unwrap()),
                if pairs.is_empty() {
                    proof.fragment_empty_tuple()
                } else {
                    proof.fragment_local(
                        FragmentReferenceKind::Boxed,
                        segment,
                        WordOffset::new(u64::try_from(key_tuple_offset).unwrap()).unwrap(),
                    )
                },
            ]);
            words.extend(
                pairs
                    .iter()
                    .map(|(_, value)| proof.fragment_small(*value).unwrap()),
            );
            if !pairs.is_empty() {
                starts.push(proof.fragment_object_start(
                    WordOffset::new(u64::try_from(key_tuple_offset).unwrap()).unwrap(),
                    FragmentObjectShape::Tuple,
                ));
                words.push(
                    proof
                        .fragment_header(ObjectKind::Tuple, u64::try_from(pairs.len()).unwrap())
                        .unwrap(),
                );
                words.extend(
                    pairs
                        .iter()
                        .map(|(key, _)| proof.fragment_small(*key).unwrap()),
                );
            }
        }
        self.root(words, starts, FragmentRootShape::Boxed)
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "the fixture spells every BEAM fun metadata field explicitly"
    )]
    fn fun_of_smalls(
        &self,
        kind: FunKind,
        module_name: &str,
        function_name: &str,
        arity: u32,
        fun_label: u32,
        index: u32,
        old_index: i32,
        old_uniq: u32,
        new_uniq: Option<[u8; 16]>,
        creator: bool,
        env: &[i64],
    ) -> (PersistentRoot, Weak<()>) {
        let proof = execution_word_proof();
        let module = atom_registry::intern_atom(&Atom::known(module_name));
        let function = atom_registry::intern_atom(&Atom::known(function_name));
        let mut words = Vec::with_capacity(1 + FRAGMENT_FUN_METADATA_WORDS + env.len());
        words.push(
            proof
                .fragment_header(
                    ObjectKind::Fun,
                    u64::try_from(FRAGMENT_FUN_METADATA_WORDS + env.len()).unwrap(),
                )
                .unwrap(),
        );
        words.push(proof.fragment_bigint_limb(match kind {
            FunKind::Local => 0,
            FunKind::External => 1,
        }));
        words.push(proof.fragment_atom(module.index()).unwrap());
        words.push(proof.fragment_atom(function.index()).unwrap());
        words.push(proof.fragment_bigint_limb(u64::from(arity)));
        words.push(proof.fragment_bigint_limb(u64::from(fun_label)));
        words.push(proof.fragment_bigint_limb(u64::from(index)));
        words.push(proof.fragment_bigint_limb(u64::from(old_index as u32)));
        words.push(proof.fragment_bigint_limb(u64::from(old_uniq)));
        let (present, low, high) = match new_uniq {
            Some(bytes) => (
                1,
                u64::from_le_bytes(bytes[..8].try_into().unwrap()),
                u64::from_le_bytes(bytes[8..].try_into().unwrap()),
            ),
            None => (0, 0, 0),
        };
        words.push(proof.fragment_bigint_limb(present));
        words.push(proof.fragment_bigint_limb(low));
        words.push(proof.fragment_bigint_limb(high));
        words.push(proof.fragment_bigint_limb(u64::from(creator)));
        words.push(proof.fragment_bigint_limb(0));
        words.push(proof.fragment_bigint_limb(0));
        words.extend(
            env.iter()
                .map(|value| proof.fragment_small(*value).unwrap()),
        );
        self.root(
            words,
            vec![
                proof.fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Fun),
            ],
            FragmentRootShape::Boxed,
        )
    }

    fn nested_fun_chain(&self, depth: usize) -> (PersistentRoot, Weak<()>) {
        assert!(depth > 0);
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let module = atom_registry::intern_atom(&Atom::known("deep_fragment_fun_module"));
        let function = atom_registry::intern_atom(&Atom::known("deep_fragment_fun_function"));
        let words_per_fun = 1 + FRAGMENT_FUN_METADATA_WORDS + 1;
        let mut words = Vec::with_capacity(depth * words_per_fun);
        let mut starts = Vec::with_capacity(depth);
        for index in 0..depth {
            let offset = index * words_per_fun;
            starts.push(proof.fragment_object_start(
                WordOffset::new(u64::try_from(offset).unwrap()).unwrap(),
                FragmentObjectShape::Fun,
            ));
            words.extend([
                proof.fragment_header(ObjectKind::Fun, 15).unwrap(),
                proof.fragment_bigint_limb(0),
                proof.fragment_atom(module.index()).unwrap(),
                proof.fragment_atom(function.index()).unwrap(),
                proof.fragment_bigint_limb(1),
                proof.fragment_bigint_limb(17),
                proof.fragment_bigint_limb(3),
                proof.fragment_bigint_limb(0),
                proof.fragment_bigint_limb(91),
                proof.fragment_bigint_limb(0),
                proof.fragment_bigint_limb(0),
                proof.fragment_bigint_limb(0),
                proof.fragment_bigint_limb(0),
                proof.fragment_bigint_limb(0),
                proof.fragment_bigint_limb(0),
            ]);
            words.push(if index + 1 == depth {
                proof.fragment_small(91).unwrap()
            } else {
                proof.fragment_local(
                    FragmentReferenceKind::Boxed,
                    segment,
                    WordOffset::new(u64::try_from(offset + words_per_fun).unwrap()).unwrap(),
                )
            });
        }
        self.root(words, starts, FragmentRootShape::Boxed)
    }

    fn compound_with_flat_map(
        &self,
        container: FragmentObjectShape,
        pairs: &[(i64, i64)],
    ) -> (PersistentRoot, Weak<()>) {
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let mut native_starts = Vec::new();
        let (mut words, map_offset, root_shape): (_, usize, _) = match container {
            FragmentObjectShape::Tuple => (
                vec![
                    proof.fragment_header(ObjectKind::Tuple, 1).unwrap(),
                    proof.fragment_local(
                        FragmentReferenceKind::Boxed,
                        segment,
                        WordOffset::new(2).unwrap(),
                    ),
                ],
                2,
                FragmentRootShape::Boxed,
            ),
            FragmentObjectShape::Cons => (
                vec![
                    proof.fragment_local(
                        FragmentReferenceKind::Boxed,
                        segment,
                        WordOffset::new(2).unwrap(),
                    ),
                    proof.fragment_nil(),
                ],
                2,
                FragmentRootShape::Cons,
            ),
            FragmentObjectShape::NativeRecord => {
                let module =
                    atom_registry::intern_atom(&Atom::known("fragment_map_container_module"));
                let name =
                    atom_registry::intern_atom(&Atom::known("fragment_map_container_record"));
                let field = atom_registry::intern_atom(&Atom::known("map"));
                let mut words = Vec::new();
                proof.append_native_record_fixture(
                    segment,
                    &mut words,
                    &mut native_starts,
                    module.index(),
                    name.index(),
                    true,
                    &[(
                        field.index(),
                        proof.fragment_local(
                            FragmentReferenceKind::Boxed,
                            segment,
                            WordOffset::new(12).unwrap(),
                        ),
                    )],
                );
                (words, 12, FragmentRootShape::Boxed)
            }
            _ => panic!("fixture container must be tuple, cons, or native record"),
        };
        let key_tuple_offset = map_offset
            .checked_add(pairs.len())
            .and_then(|offset| offset.checked_add(3))
            .unwrap();
        let mut map_words = vec![
            proof
                .fragment_header(
                    ObjectKind::FlatMap,
                    u64::try_from(pairs.len().checked_add(2).unwrap()).unwrap(),
                )
                .unwrap(),
            FragmentStorageWord::from_region_set_scalar(u64::try_from(pairs.len()).unwrap()),
            if pairs.is_empty() {
                proof.fragment_empty_tuple()
            } else {
                proof.fragment_local(
                    FragmentReferenceKind::Boxed,
                    segment,
                    WordOffset::new(u64::try_from(key_tuple_offset).unwrap()).unwrap(),
                )
            },
        ];
        map_words.extend(
            pairs
                .iter()
                .map(|(_, value)| proof.fragment_small(*value).unwrap()),
        );
        words.extend(map_words);
        if native_starts.is_empty() {
            native_starts.push(proof.fragment_object_start(WordOffset::new(0).unwrap(), container));
        }
        native_starts.push(proof.fragment_object_start(
            WordOffset::new(u64::try_from(map_offset).unwrap()).unwrap(),
            FragmentObjectShape::FlatMap,
        ));
        if !pairs.is_empty() {
            words.push(
                proof
                    .fragment_header(ObjectKind::Tuple, u64::try_from(pairs.len()).unwrap())
                    .unwrap(),
            );
            words.extend(
                pairs
                    .iter()
                    .map(|(key, _)| proof.fragment_small(*key).unwrap()),
            );
            native_starts.push(proof.fragment_object_start(
                WordOffset::new(u64::try_from(key_tuple_offset).unwrap()).unwrap(),
                FragmentObjectShape::Tuple,
            ));
        }
        self.root(words, native_starts, root_shape)
    }

    fn nested_structural_map_chain(
        &self,
        shape: FragmentObjectShape,
        depth: usize,
    ) -> (PersistentRoot, Weak<()>) {
        assert!(depth > 0);
        let kind = match shape {
            FragmentObjectShape::FlatMap => ObjectKind::FlatMap,
            FragmentObjectShape::HamtMap => ObjectKind::HamtMap,
            _ => panic!("nested structural-map fixture requires a map shape"),
        };
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let words_per_map = 6;
        let mut words = Vec::with_capacity(depth * words_per_map);
        let mut starts = Vec::with_capacity(depth * 2);
        for index in 0..depth {
            let offset = index * words_per_map;
            if kind == ObjectKind::FlatMap {
                starts.push(proof.fragment_object_start(
                    WordOffset::new(u64::try_from(offset).unwrap()).unwrap(),
                    FragmentObjectShape::Tuple,
                ));
                let map_offset = offset + 2;
                starts.push(proof.fragment_object_start(
                    WordOffset::new(u64::try_from(map_offset).unwrap()).unwrap(),
                    shape,
                ));
                words.extend([
                    proof.fragment_header(ObjectKind::Tuple, 1).unwrap(),
                    proof.fragment_small(0).unwrap(),
                    proof.fragment_header(ObjectKind::FlatMap, 3).unwrap(),
                    FragmentStorageWord::from_region_set_scalar(1),
                    proof.fragment_local(
                        FragmentReferenceKind::Boxed,
                        segment,
                        WordOffset::new(u64::try_from(offset).unwrap()).unwrap(),
                    ),
                    if index == 0 {
                        proof.fragment_small(91).unwrap()
                    } else {
                        proof.fragment_local(
                            FragmentReferenceKind::Boxed,
                            segment,
                            WordOffset::new(u64::try_from(offset - words_per_map + 2).unwrap())
                                .unwrap(),
                        )
                    },
                ]);
            } else {
                let hash_source = PersistentMapStore::new_dynamic(self.vm.clone());
                let hash = hash_source.map_update_hash_for_test(&small(0)).unwrap();
                let bitmap = 1_u64 << crate::execution_word::hamt_layout::hamt_route_index(hash, 0);
                starts.push(FragmentObjectStart::private_map_from_region_set_detach(
                    WordOffset::new(u64::try_from(offset).unwrap()).unwrap(),
                    FragmentObjectShape::Cons,
                ));
                let map_offset = offset + 2;
                starts.push(proof.fragment_object_start(
                    WordOffset::new(u64::try_from(map_offset).unwrap()).unwrap(),
                    shape,
                ));
                words.extend([
                    proof.fragment_small(0).unwrap(),
                    if index == 0 {
                        proof.fragment_small(91).unwrap()
                    } else {
                        proof.fragment_local(
                            FragmentReferenceKind::Boxed,
                            segment,
                            WordOffset::new(u64::try_from(offset - words_per_map + 2).unwrap())
                                .unwrap(),
                        )
                    },
                    proof.fragment_header(ObjectKind::HamtMap, 3).unwrap(),
                    FragmentStorageWord::from_region_set_scalar(bitmap),
                    FragmentStorageWord::from_region_set_scalar(1),
                    proof.fragment_local(
                        FragmentReferenceKind::Cons,
                        segment,
                        WordOffset::new(u64::try_from(offset).unwrap()).unwrap(),
                    ),
                ]);
            }
        }
        self.root_at_offset(
            words,
            starts,
            FragmentRootShape::Boxed,
            depth * words_per_map - 4,
        )
    }

    fn boxed_float(&self, value: f64) -> (PersistentRoot, Weak<()>) {
        let proof = execution_word_proof();
        self.root(
            vec![
                proof.fragment_header(ObjectKind::Float, 1).unwrap(),
                proof.fragment_float_payload(value).unwrap(),
            ],
            vec![
                proof
                    .fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Float),
            ],
            FragmentRootShape::Boxed,
        )
    }

    fn boxed_bigint(&self, value: &NumBigInt) -> (PersistentRoot, Weak<()>) {
        CanonicalBigInt::new(value).expect("test bignum must be canonical boxed integer");
        let proof = execution_word_proof();
        let sign = match value.sign() {
            NumBigIntSign::Minus => FragmentBigIntSign::Negative,
            NumBigIntSign::Plus => FragmentBigIntSign::Positive,
            NumBigIntSign::NoSign => unreachable!("zero is not a boxed integer"),
        };
        let limbs: Vec<_> = value.iter_u64_digits().collect();
        let mut words = vec![
            proof
                .fragment_header(ObjectKind::BigInt, u64::try_from(limbs.len() + 1).unwrap())
                .unwrap(),
            proof.fragment_bigint_sign(sign),
        ];
        words.extend(
            limbs
                .into_iter()
                .map(|limb| proof.fragment_bigint_limb(limb)),
        );
        self.root(
            words,
            vec![
                proof.fragment_object_start(
                    WordOffset::new(0).unwrap(),
                    FragmentObjectShape::BigInt,
                ),
            ],
            FragmentRootShape::Boxed,
        )
    }

    fn local_ref(&self, words: &[u32]) -> (PersistentRoot, Weak<()>) {
        let proof = execution_word_proof();
        let payload: Vec<_> = words
            .iter()
            .copied()
            .map(|word| proof.fragment_bigint_limb(u64::from(word)))
            .collect();
        let mut encoded = vec![
            proof
                .fragment_header(ObjectKind::Ref, u64::try_from(payload.len()).unwrap())
                .unwrap(),
        ];
        encoded.extend(payload);
        self.root(
            encoded,
            vec![
                proof.fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Ref),
            ],
            FragmentRootShape::Boxed,
        )
    }

    fn local_port(&self, id: u64) -> (PersistentRoot, Weak<()>) {
        let proof = execution_word_proof();
        self.root(
            vec![
                proof.fragment_header(ObjectKind::Port, 1).unwrap(),
                proof.fragment_bigint_limb(id),
            ],
            vec![
                proof.fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Port),
            ],
            FragmentRootShape::Boxed,
        )
    }

    fn local_pid(&self, id: u32, serial: u32) -> (PersistentRoot, Weak<()>) {
        let proof = execution_word_proof();
        self.root(
            vec![
                proof.fragment_header(ObjectKind::Pid, 2).unwrap(),
                proof.fragment_bigint_limb(u64::from(id)),
                proof.fragment_bigint_limb(u64::from(serial)),
            ],
            vec![
                proof.fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Pid),
            ],
            FragmentRootShape::Boxed,
        )
    }

    fn tuple_with_local_ref(&self, words: &[u32]) -> (PersistentRoot, Weak<()>) {
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let mut encoded = vec![
            proof.fragment_header(ObjectKind::Tuple, 1).unwrap(),
            proof.fragment_local(
                FragmentReferenceKind::Boxed,
                segment,
                WordOffset::new(2).unwrap(),
            ),
            proof
                .fragment_header(ObjectKind::Ref, u64::try_from(words.len()).unwrap())
                .unwrap(),
        ];
        encoded.extend(
            words
                .iter()
                .copied()
                .map(|word| proof.fragment_bigint_limb(u64::from(word))),
        );
        self.root(
            encoded,
            vec![
                proof
                    .fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Tuple),
                proof.fragment_object_start(WordOffset::new(2).unwrap(), FragmentObjectShape::Ref),
            ],
            FragmentRootShape::Boxed,
        )
    }

    fn cons_with_local_port(&self, id: u64) -> (PersistentRoot, Weak<()>) {
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        self.root(
            vec![
                proof.fragment_local(
                    FragmentReferenceKind::Boxed,
                    segment,
                    WordOffset::new(2).unwrap(),
                ),
                proof.fragment_nil(),
                proof.fragment_header(ObjectKind::Port, 1).unwrap(),
                proof.fragment_bigint_limb(id),
            ],
            vec![
                proof.fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Cons),
                proof.fragment_object_start(WordOffset::new(2).unwrap(), FragmentObjectShape::Port),
            ],
            FragmentRootShape::Cons,
        )
    }

    fn native_record_with_local_pid(&self, id: u32, serial: u32) -> (PersistentRoot, Weak<()>) {
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let module = atom_registry::intern_atom(&Atom::known("identity_record_module"));
        let name = atom_registry::intern_atom(&Atom::known("identity_record"));
        let field = atom_registry::intern_atom(&Atom::known("pid"));
        let mut words = Vec::new();
        let mut starts = Vec::new();
        proof.append_native_record_fixture(
            segment,
            &mut words,
            &mut starts,
            module.index(),
            name.index(),
            true,
            &[(
                field.index(),
                proof.fragment_local(
                    FragmentReferenceKind::Boxed,
                    segment,
                    WordOffset::new(12).unwrap(),
                ),
            )],
        );
        words.extend([
            proof.fragment_header(ObjectKind::Pid, 2).unwrap(),
            proof.fragment_bigint_limb(u64::from(id)),
            proof.fragment_bigint_limb(u64::from(serial)),
        ]);
        starts.push(
            proof.fragment_object_start(WordOffset::new(12).unwrap(), FragmentObjectShape::Pid),
        );
        self.root(words, starts, FragmentRootShape::Boxed)
    }

    fn numeric_dag_tuple(
        &self,
        integer: &NumBigInt,
        float: f64,
        shared_integer: bool,
    ) -> (PersistentRoot, Weak<()>) {
        CanonicalBigInt::new(integer).expect("test bignum must be canonical boxed integer");
        assert!(float.is_finite());
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let sign = match integer.sign() {
            NumBigIntSign::Minus => FragmentBigIntSign::Negative,
            NumBigIntSign::Plus => FragmentBigIntSign::Positive,
            NumBigIntSign::NoSign => unreachable!("zero is not a boxed integer"),
        };
        let limbs: Vec<_> = integer.iter_u64_digits().collect();
        let bigint_words = u64::try_from(limbs.len() + 2).unwrap();
        let first_bigint_offset = 4_u64;
        let second_bigint_offset = if shared_integer {
            first_bigint_offset
        } else {
            first_bigint_offset + bigint_words
        };
        let float_offset = second_bigint_offset + bigint_words;
        let mut words = vec![
            proof.fragment_header(ObjectKind::Tuple, 3).unwrap(),
            proof.fragment_local(
                FragmentReferenceKind::Boxed,
                segment,
                WordOffset::new(first_bigint_offset).unwrap(),
            ),
            proof.fragment_local(
                FragmentReferenceKind::Boxed,
                segment,
                WordOffset::new(second_bigint_offset).unwrap(),
            ),
            proof.fragment_local(
                FragmentReferenceKind::Boxed,
                segment,
                WordOffset::new(float_offset).unwrap(),
            ),
        ];
        let append_bigint = |words: &mut Vec<FragmentStorageWord>| {
            words.push(
                proof
                    .fragment_header(ObjectKind::BigInt, u64::try_from(limbs.len() + 1).unwrap())
                    .unwrap(),
            );
            words.push(proof.fragment_bigint_sign(sign));
            words.extend(
                limbs
                    .iter()
                    .copied()
                    .map(|limb| proof.fragment_bigint_limb(limb)),
            );
        };
        append_bigint(&mut words);
        if !shared_integer {
            append_bigint(&mut words);
        }
        words.extend([
            proof.fragment_header(ObjectKind::Float, 1).unwrap(),
            proof.fragment_float_payload(float).unwrap(),
        ]);

        let mut starts = vec![
            proof.fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Tuple),
            proof.fragment_object_start(
                WordOffset::new(first_bigint_offset).unwrap(),
                FragmentObjectShape::BigInt,
            ),
        ];
        if !shared_integer {
            starts.push(proof.fragment_object_start(
                WordOffset::new(second_bigint_offset).unwrap(),
                FragmentObjectShape::BigInt,
            ));
        }
        starts.push(proof.fragment_object_start(
            WordOffset::new(float_offset).unwrap(),
            FragmentObjectShape::Float,
        ));
        self.root(words, starts, FragmentRootShape::Boxed)
    }

    fn atom_tuple(&self, atom: &Atom) -> (PersistentRoot, Weak<()>) {
        let proof = execution_word_proof();
        let atom_index = atom_registry::intern_atom(atom).index();
        self.root(
            vec![
                proof.fragment_header(ObjectKind::Tuple, 1).unwrap(),
                proof.fragment_atom(atom_index).unwrap(),
            ],
            vec![
                proof
                    .fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Tuple),
            ],
            FragmentRootShape::Boxed,
        )
    }

    fn native_record_of_smalls(
        &self,
        module: &str,
        name: &str,
        is_exported: bool,
        fields: &[(&str, i64)],
    ) -> (PersistentRoot, Weak<()>) {
        let proof = execution_word_proof();
        let module = atom_registry::intern_atom(&Atom::known(module));
        let name = atom_registry::intern_atom(&Atom::known(name));
        let mut words = Vec::new();
        let mut starts = Vec::new();
        let fields: Vec<_> = fields
            .iter()
            .map(|(field, value)| {
                (
                    atom_registry::intern_atom(&Atom::known(field)).index(),
                    proof.fragment_small(*value).unwrap(),
                )
            })
            .collect();
        proof.append_native_record_fixture(
            SegmentId::new(1).unwrap(),
            &mut words,
            &mut starts,
            module.index(),
            name.index(),
            is_exported,
            &fields,
        );
        self.root(words, starts, FragmentRootShape::Boxed)
    }

    fn native_record_dag(&self, shared: bool) -> (PersistentRoot, Weak<()>) {
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let module = atom_registry::intern_atom(&Atom::known("record_dag_module"));
        let name = atom_registry::intern_atom(&Atom::known("record_dag_name"));
        let left = atom_registry::intern_atom(&Atom::known("left"));
        let right = atom_registry::intern_atom(&Atom::known("right"));
        let second_cons = if shared { 15 } else { 17 };
        let mut words = Vec::new();
        let mut starts = Vec::new();
        proof.append_native_record_fixture(
            segment,
            &mut words,
            &mut starts,
            module.index(),
            name.index(),
            true,
            &[
                (
                    left.index(),
                    proof.fragment_local(
                        FragmentReferenceKind::Cons,
                        segment,
                        WordOffset::new(15).unwrap(),
                    ),
                ),
                (
                    right.index(),
                    proof.fragment_local(
                        FragmentReferenceKind::Cons,
                        segment,
                        WordOffset::new(second_cons).unwrap(),
                    ),
                ),
            ],
        );
        starts.push(
            proof.fragment_object_start(WordOffset::new(15).unwrap(), FragmentObjectShape::Cons),
        );
        words.extend([proof.fragment_small(7).unwrap(), proof.fragment_nil()]);
        if !shared {
            starts.push(
                proof
                    .fragment_object_start(WordOffset::new(17).unwrap(), FragmentObjectShape::Cons),
            );
            words.extend([proof.fragment_small(7).unwrap(), proof.fragment_nil()]);
        }
        self.root(words, starts, FragmentRootShape::Boxed)
    }

    fn native_record_with_binary_value(&self) -> (PersistentRoot, Weak<()>) {
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let module = atom_registry::intern_atom(&Atom::known("record_binary_module"));
        let name = atom_registry::intern_atom(&Atom::known("record_binary_name"));
        let field = atom_registry::intern_atom(&Atom::known("payload"));
        let mut words = Vec::new();
        let mut starts = Vec::new();
        proof.append_native_record_fixture(
            segment,
            &mut words,
            &mut starts,
            module.index(),
            name.index(),
            false,
            &[(
                field.index(),
                proof.fragment_local(
                    FragmentReferenceKind::Boxed,
                    segment,
                    WordOffset::new(12).unwrap(),
                ),
            )],
        );
        starts.push(
            proof.fragment_object_start(WordOffset::new(12).unwrap(), FragmentObjectShape::Binary),
        );
        words.extend([
            proof.fragment_header(ObjectKind::Binary, 2).unwrap(),
            proof.fragment_bigint_limb(BINARY_WINDOW_INLINE),
            proof.fragment_bigint_limb(0),
        ]);
        self.root(words, starts, FragmentRootShape::Boxed)
    }

    fn nested_native_record(&self) -> (PersistentRoot, Weak<()>) {
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let outer_module = atom_registry::intern_atom(&Atom::known("outer_record_module"));
        let outer_name = atom_registry::intern_atom(&Atom::known("outer_record"));
        let child = atom_registry::intern_atom(&Atom::known("child"));
        let inner_module = atom_registry::intern_atom(&Atom::known("inner_record_module"));
        let inner_name = atom_registry::intern_atom(&Atom::known("inner_record"));
        let value = atom_registry::intern_atom(&Atom::known("value"));
        let mut words = Vec::new();
        let mut starts = Vec::new();
        proof.append_native_record_fixture(
            segment,
            &mut words,
            &mut starts,
            outer_module.index(),
            outer_name.index(),
            true,
            &[(
                child.index(),
                proof.fragment_local(
                    FragmentReferenceKind::Boxed,
                    segment,
                    WordOffset::new(12).unwrap(),
                ),
            )],
        );
        proof.append_native_record_fixture(
            segment,
            &mut words,
            &mut starts,
            inner_module.index(),
            inner_name.index(),
            false,
            &[(value.index(), proof.fragment_small(9).unwrap())],
        );
        self.root(words, starts, FragmentRootShape::Boxed)
    }

    fn proper_list(&self, values: &[i64]) -> (PersistentRoot, Weak<()>) {
        assert!(!values.is_empty());
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let mut words = Vec::with_capacity(values.len() * 2);
        let mut starts = Vec::with_capacity(values.len());
        for (index, value) in values.iter().enumerate() {
            let offset = u64::try_from(index * 2).unwrap();
            starts.push(proof.fragment_object_start(
                WordOffset::new(offset).unwrap(),
                FragmentObjectShape::Cons,
            ));
            words.push(proof.fragment_small(*value).unwrap());
            if index + 1 == values.len() {
                words.push(proof.fragment_nil());
            } else {
                words.push(proof.fragment_local(
                    FragmentReferenceKind::Cons,
                    segment,
                    WordOffset::new(offset + 2).unwrap(),
                ));
            }
        }
        self.root(words, starts, FragmentRootShape::Cons)
    }

    fn improper_list(&self, head: i64, tail: i64) -> (PersistentRoot, Weak<()>) {
        let proof = execution_word_proof();
        self.root(
            vec![
                proof.fragment_small(head).unwrap(),
                proof.fragment_small(tail).unwrap(),
            ],
            vec![
                proof.fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Cons),
            ],
            FragmentRootShape::Cons,
        )
    }

    fn dag_tuple(&self, shared: bool) -> (PersistentRoot, Weak<()>) {
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let second_cons = if shared { 3 } else { 5 };
        let mut words = vec![
            proof.fragment_header(ObjectKind::Tuple, 2).unwrap(),
            proof.fragment_local(
                FragmentReferenceKind::Cons,
                segment,
                WordOffset::new(3).unwrap(),
            ),
            proof.fragment_local(
                FragmentReferenceKind::Cons,
                segment,
                WordOffset::new(second_cons).unwrap(),
            ),
            proof.fragment_small(7).unwrap(),
            proof.fragment_nil(),
        ];
        let mut starts = vec![
            proof.fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Tuple),
            proof.fragment_object_start(WordOffset::new(3).unwrap(), FragmentObjectShape::Cons),
        ];
        if !shared {
            words.extend([proof.fragment_small(7).unwrap(), proof.fragment_nil()]);
            starts.push(
                proof.fragment_object_start(WordOffset::new(5).unwrap(), FragmentObjectShape::Cons),
            );
        }
        self.root(words, starts, FragmentRootShape::Boxed)
    }
}

struct PersistentMapTestResource {
    closed: AtomicBool,
    drops: Arc<AtomicUsize>,
}

impl Drop for PersistentMapTestResource {
    fn drop(&mut self) {
        self.drops.fetch_add(1, AtomicOrdering::Relaxed);
    }
}

impl ErasedResource for PersistentMapTestResource {
    fn is_closed(&self) -> bool {
        self.closed.load(AtomicOrdering::Relaxed)
    }

    fn force_close(&self) {
        self.closed.store(true, AtomicOrdering::Relaxed);
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

fn counted_resource(drops: Arc<AtomicUsize>) -> ResourceRef {
    ResourceRef::from_erased(
        Arc::new(PersistentMapTestResource {
            closed: AtomicBool::new(false),
            drops,
        }),
        "persistent-map-test-resource",
    )
}

struct TrackedPersistentMapMagic {
    drops: Arc<AtomicUsize>,
    saves: Arc<AtomicUsize>,
}

impl Drop for TrackedPersistentMapMagic {
    fn drop(&mut self) {
        self.drops.fetch_add(1, AtomicOrdering::Relaxed);
    }
}

fn track_persistent_map_magic_save(
    opaque: &Arc<dyn Any + Send + Sync>,
    _reference: &crate::Ref,
) -> Result<(), crate::MagicReferenceSaveError> {
    opaque
        .downcast_ref::<TrackedPersistentMapMagic>()
        .expect("persistent-map Magic save probe type")
        .saves
        .fetch_add(1, AtomicOrdering::Relaxed);
    Ok(())
}

fn tracked_magic_payload(
    drops: Arc<AtomicUsize>,
    saves: Arc<AtomicUsize>,
) -> (MagicPayload, Weak<TrackedPersistentMapMagic>) {
    let program = Arc::new(TrackedPersistentMapMagic { drops, saves });
    let weak = Arc::downgrade(&program);
    (
        MagicPayload::with_save_hook(program, track_persistent_map_magic_save),
        weak,
    )
}

struct HostilePersistentMapMagic(Arc<AtomicUsize>);

impl Drop for HostilePersistentMapMagic {
    fn drop(&mut self) {
        self.0.fetch_add(1, AtomicOrdering::Relaxed);
        panic!("hostile persistent-map Magic destructor");
    }
}

struct HostilePersistentMapResource {
    drops: Arc<AtomicUsize>,
}

impl Drop for HostilePersistentMapResource {
    fn drop(&mut self) {
        self.drops.fetch_add(1, AtomicOrdering::Relaxed);
        panic!("hostile persistent-map resource destructor");
    }
}

impl ErasedResource for HostilePersistentMapResource {
    fn is_closed(&self) -> bool {
        false
    }

    fn force_close(&self) {}

    fn as_any(&self) -> &dyn Any {
        self
    }
}

fn hostile_resource(drops: Arc<AtomicUsize>) -> ResourceRef {
    ResourceRef::from_erased(
        Arc::new(HostilePersistentMapResource { drops }),
        "hostile-persistent-map-resource",
    )
}

fn small(value: i64) -> PersistentRoot {
    PersistentRoot::inline(PortableImmediate::small(value).unwrap())
}

fn small_hamt_layout(
    vm: &VmIdentityDomain,
    keys: &[i64],
) -> crate::execution_word::hamt_layout::HamtRouteLayout {
    let hash_source = PersistentMapStore::new_dynamic(vm.clone());
    let hashes = keys
        .iter()
        .map(|key| hash_source.map_update_hash_for_test(&small(*key)).unwrap())
        .collect::<Vec<_>>();
    let mut pair_order = (0..keys.len()).collect::<Vec<_>>();
    pair_order.sort_by_key(|pair| keys[*pair]);
    crate::execution_word::hamt_layout::build_hamt_route_layout(&hashes, &pair_order).unwrap()
}

fn encode_test_fragment_hamt_map(
    proof: &crate::execution_word::ExecutionWordProof,
    segment: SegmentId,
    entries: &[(i64, FragmentStorageWord)],
    layout: &crate::execution_word::hamt_layout::HamtRouteLayout,
) -> (Vec<FragmentStorageWord>, Vec<FragmentObjectStart>, usize) {
    use crate::execution_word::hamt_layout::HamtRouteNode;

    fn write_node(
        proof: &crate::execution_word::ExecutionWordProof,
        segment: SegmentId,
        entries: &[(i64, FragmentStorageWord)],
        node: &HamtRouteNode,
        words: &mut [FragmentStorageWord],
    ) -> FragmentStorageWord {
        match node {
            HamtRouteNode::Leaf { pair, offset } => {
                let (key, value) = entries[*pair];
                words[*offset] = proof.fragment_small(key).unwrap();
                words[*offset + 1] = value;
                proof.fragment_local(
                    FragmentReferenceKind::Cons,
                    segment,
                    WordOffset::new(u64::try_from(*offset).unwrap()).unwrap(),
                )
            }
            HamtRouteNode::Bitmap {
                bitmap,
                children,
                offset,
            } => {
                words[*offset] = proof
                    .fragment_header(
                        ObjectKind::HamtMap,
                        u64::try_from(children.len() + 1).unwrap(),
                    )
                    .unwrap();
                words[*offset + 1] =
                    FragmentStorageWord::from_region_set_scalar(u64::from(*bitmap));
                for (ordinal, child) in children.iter().enumerate() {
                    words[*offset + 2 + ordinal] =
                        write_node(proof, segment, entries, child, words);
                }
                proof.fragment_local(
                    FragmentReferenceKind::Boxed,
                    segment,
                    WordOffset::new(u64::try_from(*offset).unwrap()).unwrap(),
                )
            }
            HamtRouteNode::Collision {
                pairs: leaves,
                offset,
            } => {
                words[*offset] = proof
                    .fragment_header(ObjectKind::Tuple, u64::try_from(leaves.len()).unwrap())
                    .unwrap();
                for (ordinal, leaf) in leaves.iter().enumerate() {
                    let (key, value) = entries[leaf.pair];
                    words[leaf.offset] = proof.fragment_small(key).unwrap();
                    words[leaf.offset + 1] = value;
                    words[*offset + 1 + ordinal] = proof.fragment_local(
                        FragmentReferenceKind::Cons,
                        segment,
                        WordOffset::new(u64::try_from(leaf.offset).unwrap()).unwrap(),
                    );
                }
                proof.fragment_local(
                    FragmentReferenceKind::Boxed,
                    segment,
                    WordOffset::new(u64::try_from(*offset).unwrap()).unwrap(),
                )
            }
        }
    }

    assert_eq!(
        entries.len(),
        layout
            .starts
            .iter()
            .filter(|start| start.shape == FragmentObjectShape::Cons)
            .count()
    );
    let mut words = vec![proof.fragment_nil(); layout.physical_words];
    for (ordinal, child) in layout.children.iter().enumerate() {
        words[layout.head_offset + 3 + ordinal] =
            write_node(proof, segment, entries, child, &mut words);
    }
    words[layout.head_offset] = proof
        .fragment_header(
            ObjectKind::HamtMap,
            u64::try_from(layout.children.len() + 2).unwrap(),
        )
        .unwrap();
    words[layout.head_offset + 1] =
        FragmentStorageWord::from_region_set_scalar(u64::from(layout.bitmap));
    words[layout.head_offset + 2] =
        FragmentStorageWord::from_region_set_scalar(u64::try_from(entries.len()).unwrap());
    let starts = layout
        .starts
        .iter()
        .map(|start| {
            let offset = WordOffset::new(u64::try_from(start.offset).unwrap()).unwrap();
            if start.private {
                FragmentObjectStart::private_map_from_region_set_detach(offset, start.shape)
            } else {
                proof.fragment_object_start(offset, start.shape)
            }
        })
        .collect();
    (words, starts, layout.head_offset)
}

fn raw_hamt_order_lineage() -> PersistentMapOrderLineage {
    PersistentMapOrderLineage::HamtDynamic
}

fn terminal_store_with_value(vm: &VmIdentityDomain, value: PersistentRoot) -> PersistentMapStore {
    let key = small(0);
    let mut workspace = PersistentSemanticWorkspace::default();
    let hash = workspace.hash_root(&FixedMapKeyState, &key).unwrap();
    let map = match OtpHamtMap::build_preplanned(
        vec![PreplannedRow::new(MapKeyHash64::from_raw(hash), key, value)],
        &PersistentSemantics,
        &mut workspace,
    ) {
        Ok(map) => map,
        Err(_) => panic!("single terminal Store row must build"),
    };
    PersistentMapStore {
        vm: vm.clone(),
        order_lineage: raw_hamt_order_lineage(),
        map,
    }
}

fn terminal_store_with_sorted_pair(
    vm: &VmIdentityDomain,
    nested_value: PersistentRoot,
) -> PersistentMapStore {
    let mut workspace = PersistentSemanticWorkspace::default();
    let mut rows = vec![(small(0), nested_value), (small(1), small(-1))]
        .into_iter()
        .map(|(key, value)| {
            let hash = workspace.hash_root(&FixedMapKeyState, &key).unwrap();
            (hash, key, value)
        })
        .collect::<Vec<_>>();
    rows.sort_by_key(|(hash, _, _)| *hash);
    let rows = rows
        .into_iter()
        .map(|(hash, key, value)| PreplannedRow::new(MapKeyHash64::from_raw(hash), key, value))
        .collect();
    let map = match OtpHamtMap::build_preplanned(rows, &PersistentSemantics, &mut workspace) {
        Ok(map) => map,
        Err(_) => panic!("two-row terminal Store must build"),
    };
    PersistentMapStore {
        vm: vm.clone(),
        order_lineage: raw_hamt_order_lineage(),
        map,
    }
}

fn forced_collision_store(
    vm: &VmIdentityDomain,
    pairs: Vec<(PersistentRoot, PersistentRoot)>,
) -> PersistentMapStore {
    let rows = pairs
        .into_iter()
        .map(|(key, value)| PreplannedRow::new(MapKeyHash64::from_raw(37), key, value))
        .collect();
    let mut workspace = PersistentSemanticWorkspace::default();
    let map = match OtpHamtMap::build_preplanned(rows, &PersistentSemantics, &mut workspace) {
        Ok(map) => map,
        Err(_) => panic!("sorted forced-collision rows must build"),
    };
    PersistentMapStore {
        vm: vm.clone(),
        order_lineage: raw_hamt_order_lineage(),
        map,
    }
}

fn nil() -> PersistentRoot {
    PersistentRoot::inline(PortableImmediate::nil())
}

fn atom(name: &str) -> PersistentRoot {
    PersistentRoot::inline(PortableImmediate::atom(Atom::known(name)))
}

fn assert_small(root: &PersistentRoot, expected: i64) {
    assert_eq!(
        root.as_inline().and_then(PortableImmediate::as_small),
        Some(expected)
    );
}

fn physical_small_values(store: &PersistentMapStore) -> Vec<i64> {
    let mut cursor = store.cursor().unwrap();
    let mut values = Vec::with_capacity(store.len());
    while let Some((_, value)) = cursor.current() {
        values.push(value.as_inline().unwrap().as_small().unwrap());
        cursor.advance().unwrap();
    }
    values
}

#[test]
fn layouts_pin_compact_nodes_entries_and_cursor_state() {
    assert_eq!(
        size_of::<OtpHamtEntry<PersistentRoot, PersistentRoot>>(),
        88
    );
    assert_eq!(
        align_of::<OtpHamtEntry<PersistentRoot, PersistentRoot>>(),
        8
    );
    // The cursor retains the complete sixteen-level HAMT route plus one
    // checked twenty-one-frame collision-sequence path without heap
    // scratch. The occupancy-derived sequence bound keeps this fixed.
    assert_eq!(size_of::<PersistentMapCursor>(), 968);
    assert_eq!(size_of::<PersistentMapStore>(), 48);
}

#[test]
fn immediate_put_lookup_replace_remove_and_old_versions_are_exact() {
    let vm = VmIdentityDomain::new();
    let empty = PersistentMapStore::new_hamt_dynamic(vm.clone());
    assert!(empty.is_empty());

    let first = empty.scope(&vm).unwrap().put(small(1), small(10)).unwrap();
    assert!(first.report.inserted);
    assert_eq!(first.store.len(), 1);
    let second = first
        .store
        .scope(&vm)
        .unwrap()
        .put(atom("k"), nil())
        .unwrap();
    assert_eq!(second.store.len(), 2);
    let replaced = second
        .store
        .scope(&vm)
        .unwrap()
        .put(small(1), small(11))
        .unwrap();
    assert!(replaced.report.replaced);
    assert_eq!(replaced.store.len(), 2);

    let (old, _) = second.store.scope(&vm).unwrap().get(&small(1)).unwrap();
    assert_small(old.unwrap().value(), 10);
    let (new, _) = replaced.store.scope(&vm).unwrap().get(&small(1)).unwrap();
    let new = new.unwrap();
    assert_small(new.key(), 1);
    assert_small(new.value(), 11);

    let removed = replaced
        .store
        .scope(&vm)
        .unwrap()
        .remove(&small(1))
        .unwrap();
    assert!(removed.report.removed);
    assert_eq!(removed.store.len(), 1);
    assert!(
        removed
            .store
            .scope(&vm)
            .unwrap()
            .get(&small(1))
            .unwrap()
            .0
            .is_none()
    );
    assert!(
        replaced
            .store
            .scope(&vm)
            .unwrap()
            .get(&small(1))
            .unwrap()
            .0
            .is_some()
    );
}

#[test]
fn duplicate_policies_and_update_existing_are_atomic() {
    let vm = VmIdentityDomain::new();
    let store = PersistentMapStore::from_hamt_pairs_last_wins(
        vm.clone(),
        vec![(small(1), small(10)), (small(1), small(20))],
    )
    .unwrap();
    let leases = store.observe().unwrap();
    assert_eq!(
        (
            leases.binary_lease_retained_words,
            leases.binary_lease_count
        ),
        (0, 0)
    );
    assert_eq!(store.len(), 1);
    let found = store.scope(&vm).unwrap().get(&small(1)).unwrap().0.unwrap();
    assert_small(found.value(), 20);

    assert_eq!(
        PersistentMapStore::from_hamt_pairs_reject_duplicates(
            vm.clone(),
            vec![(small(1), small(10)), (small(1), small(20))]
        )
        .err()
        .unwrap(),
        PersistentMapRejection::DuplicateKey
    );
    assert_eq!(
        store
            .scope(&vm)
            .unwrap()
            .update_existing(small(2), small(30))
            .err()
            .unwrap(),
        PersistentMapRejection::MissingKey
    );
    let updated = store
        .scope(&vm)
        .unwrap()
        .update_existing(small(1), small(30))
        .unwrap();
    assert_small(
        updated
            .store
            .scope(&vm)
            .unwrap()
            .get(&small(1))
            .unwrap()
            .0
            .unwrap()
            .value(),
        30,
    );
}

#[test]
fn lookup_precedence_and_same_storage_noop_preserve_exact_owners() {
    let domains = TestDomains::new();
    let (stored_key, stored_key_probe) = domains.tuple_of_smalls(&[1]);
    let (stored_value, stored_value_probe) = domains.tuple_of_smalls(&[2]);
    let store = PersistentMapStore::new_hamt_dynamic(domains.vm.clone())
        .scope(&domains.vm)
        .unwrap()
        .put(stored_key, stored_value)
        .unwrap()
        .store;
    let stored = store
        .scope(&domains.vm)
        .unwrap()
        .get(&domains.tuple_of_smalls(&[1]).0)
        .unwrap()
        .0
        .unwrap();

    let incoming_key = stored.key().clone();
    let incoming_value = stored.value().clone();
    let no_op = store
        .scope(&domains.vm)
        .unwrap()
        .put(incoming_key, incoming_value)
        .unwrap();
    assert!(!no_op.report.inserted);
    assert!(!no_op.report.replaced);
    let unused = no_op.unused.as_ref().expect("same-storage pair is unused");
    assert!(unused.0.same_storage(stored.key()));
    assert!(unused.1.same_storage(stored.value()));
    let after = no_op
        .store
        .scope(&domains.vm)
        .unwrap()
        .get(stored.key())
        .unwrap()
        .0
        .unwrap();
    assert!(Arc::ptr_eq(&stored.entry, &after.entry));

    let duplicate = store
        .scope(&domains.vm)
        .unwrap()
        .put_reject_duplicate(stored.key().clone(), stored.value().clone())
        .err()
        .unwrap();
    let (cause, duplicate_key, duplicate_value) = duplicate.into_parts();
    assert_eq!(cause, PersistentMapRejection::DuplicateKey);
    assert!(duplicate_key.same_storage(stored.key()));
    assert!(duplicate_value.same_storage(stored.value()));

    let missing = store
        .scope(&domains.vm)
        .unwrap()
        .update_existing(small(99), stored.value().clone())
        .err()
        .unwrap();
    let (cause, missing_key, missing_value) = missing.into_parts();
    assert_eq!(cause, PersistentMapRejection::MissingKey);
    assert!(missing_key.same_storage(&small(99)));
    assert!(missing_value.same_storage(stored.value()));
    assert!(stored_key_probe.upgrade().is_some());
    assert!(stored_value_probe.upgrade().is_some());
}

#[test]
fn point_replacement_installs_incoming_pair_and_preserves_precedence() {
    let domains = TestDomains::new();
    let (stored_key, stored_key_probe) = domains.tuple_of_smalls(&[7]);
    let (stored_value, stored_value_probe) = domains.tuple_of_smalls(&[70]);
    let source = PersistentMapStore::new_hamt_dynamic(domains.vm.clone())
        .scope(&domains.vm)
        .unwrap()
        .put(stored_key, stored_value)
        .unwrap()
        .store;
    let stored = source
        .scope(&domains.vm)
        .unwrap()
        .get(&domains.tuple_of_smalls(&[7]).0)
        .unwrap()
        .0
        .unwrap();

    let same_storage_key = stored.key().clone();
    let (changed_value, changed_value_probe) = domains.tuple_of_smalls(&[71]);
    let same_key_change = source
        .scope(&domains.vm)
        .unwrap()
        .put(same_storage_key, changed_value)
        .unwrap();
    assert!(same_key_change.report.replaced);
    assert!(same_key_change.unused.is_none());
    assert!(same_key_change.previous.is_some());
    assert!(changed_value_probe.upgrade().is_some());
    drop(same_key_change);
    assert!(changed_value_probe.upgrade().is_none());

    let (incoming_key, incoming_key_probe) = domains.tuple_of_smalls(&[7]);
    let incoming_key_identity = incoming_key.fragment_storage_identity().unwrap();
    let (incoming_value, incoming_value_probe) = domains.tuple_of_smalls(&[72]);
    let replaced = source
        .scope(&domains.vm)
        .unwrap()
        .put(incoming_key, incoming_value)
        .unwrap();
    let replacement_entry = replaced
        .store
        .scope(&domains.vm)
        .unwrap()
        .get(&domains.tuple_of_smalls(&[7]).0)
        .unwrap()
        .0
        .unwrap();
    assert_eq!(
        replacement_entry.key().fragment_storage_identity(),
        Some(incoming_key_identity)
    );
    assert!(incoming_key_probe.upgrade().is_some());
    assert!(incoming_value_probe.upgrade().is_some());
    drop(source);
    drop(stored);
    assert!(stored_key_probe.upgrade().is_some());
    assert!(stored_value_probe.upgrade().is_some());
    drop(replaced.previous);
    assert!(stored_key_probe.upgrade().is_none());
    assert!(stored_value_probe.upgrade().is_none());
    drop(replacement_entry);
    drop(replaced.store);
    assert!(incoming_key_probe.upgrade().is_none());
    assert!(incoming_value_probe.upgrade().is_none());

    let base = PersistentMapStore::new_hamt_dynamic(domains.vm.clone())
        .scope(&domains.vm)
        .unwrap()
        .put(domains.tuple_of_smalls(&[9]).0, small(90))
        .unwrap()
        .store;
    let (duplicate_key, _) = domains.tuple_of_smalls(&[9]);
    let duplicate_value = duplicate_key.clone();
    assert_eq!(
        base.scope(&domains.vm)
            .unwrap()
            .put_reject_duplicate(duplicate_key, duplicate_value)
            .err()
            .unwrap()
            .cause(),
        &PersistentMapRejection::DuplicateKey
    );

    let (missing_key, _) = domains.tuple_of_smalls(&[10]);
    let missing_value = missing_key.clone();
    assert_eq!(
        base.scope(&domains.vm)
            .unwrap()
            .update_existing(missing_key, missing_value)
            .err()
            .unwrap()
            .cause(),
        &PersistentMapRejection::MissingKey
    );

    let (aliased_key, _) = domains.tuple_of_smalls(&[9]);
    let aliased_value = aliased_key.clone();
    assert_eq!(
        base.scope(&domains.vm)
            .unwrap()
            .put(aliased_key, aliased_value)
            .err()
            .unwrap()
            .cause(),
        &PersistentMapRejection::AliasedIndependentCohorts
    );

    let (shared_equal_key, _) = domains.tuple_of_smalls(&[9]);
    let retained_shared_key = shared_equal_key.clone();
    let (exclusive_value, _) = domains.tuple_of_smalls(&[91]);
    assert!(matches!(
        base.scope(&domains.vm)
            .unwrap()
            .put(shared_equal_key, exclusive_value)
            .err()
            .unwrap()
            .cause(),
        PersistentMapRejection::SharedFragmentCohort { strong_count: 2 }
    ));
    drop(retained_shared_key);
}

#[test]
fn flat_replacement_retains_stored_key_and_returns_incoming_owner() {
    let domains = TestDomains::new();
    let (stored_key, stored_key_probe) = domains.tuple_of_smalls(&[17, 19]);
    let stored_key_identity = stored_key.fragment_storage_identity().unwrap();
    let (stored_value, stored_value_probe) = domains.tuple_of_smalls(&[23]);
    let source = PersistentMapStore::from_flat_pairs_last_wins(
        domains.vm.clone(),
        vec![(stored_key, stored_value)],
    )
    .unwrap();

    let (incoming_key, incoming_key_probe) = domains.tuple_of_smalls(&[17, 19]);
    let incoming_key_identity = incoming_key.fragment_storage_identity().unwrap();
    let incoming_witness = incoming_key.clone();
    let (incoming_value, incoming_value_probe) = domains.tuple_of_smalls(&[29]);
    let mutation = source
        .scope(&domains.vm)
        .unwrap()
        .put(incoming_key, incoming_value)
        .expect("flat replacement does not require the unused incoming key to be exclusive");
    let PersistentMapMutation {
        store,
        previous,
        unused,
        unused_key,
        ..
    } = mutation;
    assert!(unused.is_none());
    let unused_key = unused_key.expect("flat replacement returns the incoming key unused");
    assert_eq!(
        unused_key.fragment_storage_identity(),
        Some(incoming_key_identity)
    );

    let (query, query_probe) = domains.tuple_of_smalls(&[17, 19]);
    let entry = store
        .scope(&domains.vm)
        .unwrap()
        .get(&query)
        .unwrap()
        .0
        .unwrap();
    assert_eq!(
        entry.key().fragment_storage_identity(),
        Some(stored_key_identity)
    );
    assert_ne!(
        entry.key().fragment_storage_identity(),
        Some(incoming_key_identity)
    );

    drop((query, entry, incoming_witness));
    assert!(query_probe.upgrade().is_none());
    assert!(incoming_key_probe.upgrade().is_some());
    drop(unused_key);
    assert!(incoming_key_probe.upgrade().is_none());
    drop((source, previous));
    assert!(stored_key_probe.upgrade().is_some());
    assert!(stored_value_probe.upgrade().is_none());
    drop(store);
    assert!(stored_key_probe.upgrade().is_none());
    assert!(incoming_value_probe.upgrade().is_none());
}

#[test]
fn semantic_workspace_faults_return_exact_point_and_bulk_sources() {
    let domains = TestDomains::new();
    let mut point_finished = false;
    for ordinal in 0..32 {
        let store = PersistentMapStore::new_hamt_dynamic(domains.vm.clone());
        let (key, key_probe) = domains.tuple_of_smalls(&[1, 2, 3]);
        let (value, value_probe) = domains.tuple_of_smalls(&[4, 5, 6]);
        arm_semantic_reserve_fault(ordinal);
        match store.scope(&domains.vm).unwrap().put(key, value) {
            Err(error) => {
                let (cause, key, value) = error.into_parts();
                assert!(matches!(cause, PersistentMapRejection::Storage { .. }));
                assert!(key_probe.upgrade().is_some());
                assert!(value_probe.upgrade().is_some());
                assert!(store.is_empty());
                drop((key, value));
                assert!(key_probe.upgrade().is_none());
                assert!(value_probe.upgrade().is_none());
                assert!(!clear_semantic_reserve_fault().0);
            }
            Ok(mutation) => {
                let (armed, attempts) = clear_semantic_reserve_fault();
                assert!(armed);
                assert!(attempts <= ordinal);
                drop(mutation);
                point_finished = true;
                break;
            }
        }
    }
    assert!(point_finished, "point workspace reserve census is bounded");

    let mut bulk_finished = false;
    for ordinal in 0..64 {
        let (key1, key1_probe) = domains.tuple_of_smalls(&[10, 11]);
        let (value1, value1_probe) = domains.tuple_of_smalls(&[12, 13]);
        let (key2, key2_probe) = domains.tuple_of_smalls(&[20, 21]);
        let (value2, value2_probe) = domains.tuple_of_smalls(&[22, 23]);
        let pairs = vec![(key1, value1), (key2, value2)];
        let source_ptr = pairs.as_ptr();
        let source_capacity = pairs.capacity();
        arm_semantic_reserve_fault(ordinal);
        match PersistentMapStore::from_hamt_pairs_last_wins(domains.vm.clone(), pairs) {
            Err(error) => {
                let (cause, pairs) = error.into_parts();
                assert!(matches!(cause, PersistentMapRejection::Storage { .. }));
                assert_eq!(pairs.as_ptr(), source_ptr);
                assert_eq!(pairs.capacity(), source_capacity);
                for probe in [&key1_probe, &value1_probe, &key2_probe, &value2_probe] {
                    assert!(probe.upgrade().is_some());
                }
                drop(pairs);
                for probe in [&key1_probe, &value1_probe, &key2_probe, &value2_probe] {
                    assert!(probe.upgrade().is_none());
                }
                assert!(!clear_semantic_reserve_fault().0);
            }
            Ok(store) => {
                let (armed, attempts) = clear_semantic_reserve_fault();
                assert!(armed);
                assert!(attempts <= ordinal);
                assert_eq!(store.len(), 2);
                drop(store);
                bulk_finished = true;
                break;
            }
        }
    }
    assert!(bulk_finished, "bulk workspace reserve census is bounded");
}

#[test]
fn order_lineage_reserve_faults_return_bulk_input_and_preserve_point_source() {
    let vm = VmIdentityDomain::new();
    for ordinal in 0..=2 {
        let pairs = vec![(small(2), small(20)), (small(1), small(10))];
        let pointer = pairs.as_ptr();
        let capacity = pairs.capacity();
        arm_lineage_reserve_fault(ordinal);
        match PersistentMapStore::from_flat_pairs_last_wins(vm.clone(), pairs) {
            Err(error) => {
                let (cause, returned) = error.into_parts();
                assert!(matches!(cause, PersistentMapRejection::Storage { .. }));
                assert_eq!(returned.as_ptr(), pointer);
                assert_eq!(returned.capacity(), capacity);
                assert_eq!(clear_lineage_reserve_fault(), (false, ordinal + 1));
            }
            Ok(store) => {
                assert_eq!(ordinal, 2);
                assert_eq!(clear_lineage_reserve_fault(), (true, 2));
                assert_eq!(store.len(), 2);
            }
        }
    }

    let flat = PersistentMapStore::from_flat_pairs_last_wins(
        vm.clone(),
        vec![(small(1), small(10)), (small(3), small(30))],
    )
    .unwrap();
    let before = flat.observe().unwrap();
    for (key, value) in [
        (small(2), small(20)),
        (small(3), small(300)),
        (small(3), small(30)),
    ] {
        arm_lineage_reserve_fault(0);
        let error = flat
            .scope(&vm)
            .unwrap()
            .put(key, value)
            .err()
            .expect("each Flat put lineage reserve is fallible");
        assert!(matches!(
            error.cause(),
            PersistentMapRejection::Storage { .. }
        ));
        assert_eq!(clear_lineage_reserve_fault(), (false, 1));
        assert_eq!(flat.observe().unwrap(), before);
    }
    arm_lineage_reserve_fault(0);
    assert!(matches!(
        flat.scope(&vm).unwrap().remove(&small(1)),
        Err(PersistentMapRejection::Storage { .. })
    ));
    assert_eq!(clear_lineage_reserve_fault(), (false, 1));
    assert_eq!(flat.observe().unwrap(), before);

    for ordinal in 0..=1 {
        let hamt = PersistentMapStore::from_hamt_pairs_last_wins(
            vm.clone(),
            (0..33).map(|key| (small(key), small(key))).collect(),
        )
        .unwrap();
        let before = hamt.observe().unwrap();
        arm_lineage_reserve_fault(ordinal);
        assert!(matches!(
            hamt.scope(&vm).unwrap().remove(&small(32)),
            Err(PersistentMapRejection::Storage { .. })
        ));
        assert_eq!(clear_lineage_reserve_fault(), (false, ordinal + 1));
        assert_eq!(hamt.observe().unwrap(), before);
    }
}

#[test]
fn empty_bulk_is_inert_and_leaves_fault_selectors_armed() {
    let vm = VmIdentityDomain::new();

    arm_semantic_reserve_fault(0);
    let empty = PersistentMapStore::from_hamt_pairs_last_wins(vm.clone(), Vec::new()).unwrap();
    assert!(empty.is_empty());
    let error = PersistentMapStore::from_hamt_pairs_last_wins(
        vm.clone(),
        vec![(small(1), small(2)), (small(3), small(4))],
    )
    .err()
    .unwrap();
    assert!(matches!(
        error.cause(),
        PersistentMapRejection::Storage { .. }
    ));
    assert_eq!(clear_semantic_reserve_fault(), (false, 1));

    arm_bulk_semantic_contract_fault();
    let empty =
        PersistentMapStore::from_hamt_pairs_reject_duplicates(vm.clone(), Vec::new()).unwrap();
    assert!(empty.is_empty());
    let error = PersistentMapStore::from_hamt_pairs_last_wins(
        vm.clone(),
        vec![(small(1), small(2)), (small(3), small(4))],
    )
    .err()
    .unwrap();
    assert!(matches!(
        error.cause(),
        PersistentMapRejection::SemanticContract { .. }
    ));
    assert_eq!(
        PersistentMapStore::from_hamt_pairs_last_wins(
            vm.clone(),
            vec![(small(5), small(6)), (small(7), small(8))],
        )
        .unwrap()
        .len(),
        2
    );

    let empty = PersistentMapStore::from_pairs_with_kernel_reserve_fault(vm.clone(), Vec::new(), 0)
        .unwrap();
    assert!(empty.is_empty());
    let error = PersistentMapStore::from_pairs_with_kernel_reserve_fault(
        vm,
        vec![(small(1), small(2)), (small(3), small(4))],
        0,
    )
    .err()
    .unwrap();
    assert!(matches!(
        error.cause(),
        PersistentMapRejection::Storage { .. }
    ));
}

#[test]
fn bulk_kernel_failures_return_the_exact_source_vec_and_owners() {
    let domains = TestDomains::new();
    let mut reached_success = false;
    for ordinal in 0..64 {
        let (key1, key1_probe) = domains.tuple_of_smalls(&[1]);
        let (value1, value1_probe) = domains.tuple_of_smalls(&[11]);
        let (key2, key2_probe) = domains.tuple_of_smalls(&[2]);
        let (value2, value2_probe) = domains.tuple_of_smalls(&[22]);
        let key1_identity = key1.fragment_storage_identity().unwrap();
        let value1_identity = value1.fragment_storage_identity().unwrap();
        let key2_identity = key2.fragment_storage_identity().unwrap();
        let value2_identity = value2.fragment_storage_identity().unwrap();
        let pairs = vec![(key1, value1), (key2, value2)];
        let source_ptr = pairs.as_ptr();
        let source_capacity = pairs.capacity();
        match PersistentMapStore::from_pairs_with_kernel_reserve_fault(
            domains.vm.clone(),
            pairs,
            ordinal,
        ) {
            Err(error) => {
                let (cause, pairs) = error.into_parts();
                assert!(matches!(cause, PersistentMapRejection::Storage { .. }));
                assert_eq!(pairs.as_ptr(), source_ptr);
                assert_eq!(pairs.capacity(), source_capacity);
                assert_eq!(pairs.len(), 2);
                assert_eq!(pairs[0].0.fragment_storage_identity(), Some(key1_identity));
                assert_eq!(
                    pairs[0].1.fragment_storage_identity(),
                    Some(value1_identity)
                );
                assert_eq!(pairs[1].0.fragment_storage_identity(), Some(key2_identity));
                assert_eq!(
                    pairs[1].1.fragment_storage_identity(),
                    Some(value2_identity)
                );
                for root in [&pairs[0].0, &pairs[0].1, &pairs[1].0, &pairs[1].1] {
                    assert_eq!(root.fragment_backing_strong_count(), Some(1));
                }
                for probe in [&key1_probe, &value1_probe, &key2_probe, &value2_probe] {
                    assert!(probe.upgrade().is_some());
                }
                drop(pairs);
                for probe in [&key1_probe, &value1_probe, &key2_probe, &value2_probe] {
                    assert!(probe.upgrade().is_none());
                }
            }
            Ok(store) => {
                assert_eq!(store.len(), 2);
                drop(store);
                for probe in [&key1_probe, &value1_probe, &key2_probe, &value2_probe] {
                    assert!(probe.upgrade().is_none());
                }
                reached_success = true;
                break;
            }
        }
    }
    assert!(reached_success, "kernel bulk reserve census is bounded");

    let (key1, key1_probe) = domains.tuple_of_smalls(&[31]);
    let (value1, value1_probe) = domains.tuple_of_smalls(&[41]);
    let (key2, key2_probe) = domains.tuple_of_smalls(&[32]);
    let (value2, value2_probe) = domains.tuple_of_smalls(&[42]);
    let pairs = vec![(key1, value1), (key2, value2)];
    let source_ptr = pairs.as_ptr();
    let source_capacity = pairs.capacity();
    arm_bulk_semantic_contract_fault();
    let error = PersistentMapStore::from_hamt_pairs_last_wins(domains.vm.clone(), pairs)
        .err()
        .unwrap();
    let (cause, pairs) = error.into_parts();
    assert!(matches!(
        cause,
        PersistentMapRejection::SemanticContract { .. }
    ));
    assert_eq!(pairs.as_ptr(), source_ptr);
    assert_eq!(pairs.capacity(), source_capacity);
    for root in [&pairs[0].0, &pairs[0].1, &pairs[1].0, &pairs[1].1] {
        assert_eq!(root.fragment_backing_strong_count(), Some(1));
    }
    drop(pairs);
    for probe in [&key1_probe, &value1_probe, &key2_probe, &value2_probe] {
        assert!(probe.upgrade().is_none());
    }
    assert_eq!(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(small(51), small(61)), (small(52), small(62))],
        )
        .unwrap()
        .len(),
        2
    );
}

#[test]
fn bulk_last_wins_retains_the_last_equal_key_and_value_owners() {
    let domains = TestDomains::new();
    for source_order in [
        PersistentMapSourceOrder::Flat,
        PersistentMapSourceOrder::HamtDynamic,
    ] {
        let (first_key, first_key_probe) = domains.tuple_of_smalls(&[71, 73]);
        let (first_value, first_value_probe) = domains.tuple_of_smalls(&[79]);
        let (last_key, last_key_probe) = domains.tuple_of_smalls(&[71, 73]);
        let last_key_identity = last_key.fragment_storage_identity().unwrap();
        let (last_value, last_value_probe) = domains.tuple_of_smalls(&[83]);
        let last_value_identity = last_value.fragment_storage_identity().unwrap();
        let store = PersistentMapStore::from_pair_vec(
            domains.vm.clone(),
            vec![(first_key, first_value), (last_key, last_value)],
            PutPolicy::LastWins,
            source_order,
            PersistentMapBulkCohortPolicy::ExclusiveIndependent,
            None,
            None,
        )
        .unwrap();
        assert!(first_key_probe.upgrade().is_none());
        assert!(first_value_probe.upgrade().is_none());
        assert!(last_key_probe.upgrade().is_some());
        assert!(last_value_probe.upgrade().is_some());

        let (query, query_probe) = domains.tuple_of_smalls(&[71, 73]);
        let entry = store
            .scope(&domains.vm)
            .unwrap()
            .get(&query)
            .unwrap()
            .0
            .unwrap();
        assert_eq!(
            entry.key().fragment_storage_identity(),
            Some(last_key_identity)
        );
        assert_eq!(
            entry.value().fragment_storage_identity(),
            Some(last_value_identity)
        );
        drop((query, entry, store));
        assert!(query_probe.upgrade().is_none());
        assert!(last_key_probe.upgrade().is_none());
        assert!(last_value_probe.upgrade().is_none());
    }
}

#[test]
fn bulk_planner_handles_one_hundred_thousand_reverse_unique_rows() {
    let vm = VmIdentityDomain::new();
    let pairs: Vec<_> = (0_i64..100_000)
        .rev()
        .map(|value| (small(value), small(value + 1)))
        .collect();
    let store = PersistentMapStore::from_hamt_pairs_last_wins(vm.clone(), pairs).unwrap();
    assert_eq!(store.len(), 100_000);
    for key in [0, 50_000, 99_999] {
        let found = store
            .scope(&vm)
            .unwrap()
            .get(&small(key))
            .unwrap()
            .0
            .unwrap();
        assert_small(found.value(), key + 1);
    }
}

#[test]
fn compound_semantics_ignore_fragment_identity_and_dag_topology() {
    let domains = TestDomains::new();
    let (shared, _) = domains.dag_tuple(true);
    let (duplicated, _) = domains.dag_tuple(false);
    let routing = FixedMapKeyState;
    let (shared_hash, _) = semantic_hash(&routing, &shared).unwrap();
    let (duplicated_hash, _) = semantic_hash(&routing, &duplicated).unwrap();
    assert_eq!(shared_hash, duplicated_hash);
    assert!(semantic_equal(&shared, &duplicated).unwrap().0);

    let inserted = PersistentMapStore::new_hamt_dynamic(domains.vm.clone())
        .scope(&domains.vm)
        .unwrap()
        .put(shared, small(9))
        .unwrap();
    let found = inserted
        .store
        .scope(&domains.vm)
        .unwrap()
        .get(&duplicated)
        .unwrap()
        .0
        .unwrap();
    assert_small(found.value(), 9);
}

#[test]
fn bulk_workspace_latch_covers_deep_wide_and_asymmetric_dag_without_growth() {
    let domains = TestDomains::new();
    // Exercise iterative workspace reuse under the distinct selected-pair
    // bound, then pin a separate 2,048-cell single-key build below.
    let deep_values: Vec<_> = (0_i64..257).collect();
    let deep = domains.proper_list(&deep_values).0;
    let mut deep_peer_values = deep_values.clone();
    *deep_peer_values.last_mut().unwrap() = 258;
    let deep_peer = domains.proper_list(&deep_peer_values).0;
    let wide_values: Vec<_> = (0_i64..256).collect();
    let wide_left = domains.tuple_of_smalls(&wide_values).0;
    let mut wide_right_values = wide_values.clone();
    *wide_right_values.last_mut().unwrap() = 257;
    let wide_right = domains.tuple_of_smalls(&wide_right_values).0;
    let shared = domains.dag_tuple(true).0;
    let duplicated = domains.dag_tuple(false).0;

    let mut workspace = PersistentSemanticWorkspace::default();
    workspace.begin_bulk_operation();
    let mut signatures = Vec::new();
    for root in [&deep, &deep_peer, &shared, &duplicated] {
        signatures.push(
            workspace
                .hash_root_with_signature(&FixedMapKeyState, root)
                .unwrap()
                .1,
        );
    }
    let mut bound_indices = Vec::with_capacity(4);
    let mut bound_scratch = [0; 4];
    let selected = [(0, 0), (1, 1), (2, 2), (3, 3)];
    let bounds = prepare_semantic_pair_bounds(
        &selected,
        &signatures,
        &mut bound_indices,
        &mut bound_scratch,
    )
    .unwrap();
    assert!(signatures[0].object_count >= 257);
    assert!(signatures[0].max_object_arity >= 2);
    workspace
        .prune_fragment_schedules_to_selected(&selected, &signatures)
        .unwrap();
    assert_eq!(workspace.fragment_schedule_indices.len(), selected.len());
    assert!(
        workspace
            .fragment_schedule_indices
            .values()
            .all(Option::is_none)
    );
    workspace
        .finish_bulk_preparation(
            bounds.0,
            bounds.1,
            prepare_nested_semantic_bounds(&selected, &signatures).unwrap(),
            MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES,
        )
        .unwrap();
    let _ = clear_semantic_reserve_fault();
    assert_eq!(
        workspace.compare_roots(&deep, &deep_peer).unwrap(),
        Ordering::Less
    );
    assert_eq!(
        workspace.compare_roots(&shared, &duplicated).unwrap(),
        Ordering::Equal
    );
    assert_eq!(clear_semantic_reserve_fault(), (false, 0));
    workspace.finish_bulk_operation();

    let mut wide_workspace = PersistentSemanticWorkspace::default();
    wide_workspace.begin_bulk_operation();
    let wide_signatures = [&wide_left, &wide_right].map(|root| {
        wide_workspace
            .hash_root_with_signature(&FixedMapKeyState, root)
            .unwrap()
            .1
    });
    let mut wide_bound_indices = Vec::with_capacity(2);
    let mut wide_bound_scratch = [0; 2];
    let wide_selected = [(0, 0), (1, 1)];
    let wide_bounds = prepare_semantic_pair_bounds(
        &wide_selected,
        &wide_signatures,
        &mut wide_bound_indices,
        &mut wide_bound_scratch,
    )
    .unwrap();
    assert_eq!(wide_signatures[0].object_count, 1);
    assert_eq!(wide_signatures[0].max_object_arity, 256);
    wide_workspace
        .prune_fragment_schedules_to_selected(&wide_selected, &wide_signatures)
        .unwrap();
    assert_eq!(
        wide_workspace.fragment_schedule_indices.len(),
        wide_selected.len()
    );
    assert!(
        wide_workspace
            .fragment_schedule_indices
            .values()
            .all(Option::is_none)
    );
    wide_workspace
        .finish_bulk_preparation(
            wide_bounds.0,
            wide_bounds.1,
            prepare_nested_semantic_bounds(&wide_selected, &wide_signatures).unwrap(),
            MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES,
        )
        .unwrap();
    let _ = clear_semantic_reserve_fault();
    assert_eq!(
        wide_workspace
            .compare_roots(&wide_left, &wide_right)
            .unwrap(),
        Ordering::Less
    );
    assert_eq!(clear_semantic_reserve_fault(), (false, 0));
    wide_workspace.finish_bulk_operation();

    let mixed_deep_key = domains.proper_list(&deep_values).0;
    let mixed_wide_value = domains.tuple_of_smalls(&wide_values).0;
    let mixed_wide_key = domains.tuple_of_smalls(&wide_right_values).0;
    let _ = clear_pair_latch_reserve_attempts();
    let mixed = PersistentMapStore::from_hamt_pairs_last_wins(
        domains.vm.clone(),
        vec![
            (mixed_deep_key, mixed_wide_value),
            (mixed_wide_key, small(99)),
        ],
    )
    .unwrap();
    assert_eq!(mixed.len(), 2);
    assert_eq!(clear_pair_latch_reserve_attempts(), 2);

    let very_deep_values: Vec<_> = (0_i64..2_048).collect();
    let very_deep_value = domains.proper_list(&very_deep_values).0;
    let value_only_depth = PersistentMapStore::from_hamt_pairs_last_wins(
        domains.vm.clone(),
        vec![(small(501), very_deep_value), (small(502), small(503))],
    )
    .unwrap();
    assert_eq!(value_only_depth.len(), 2);

    let very_deep_key = domains.proper_list(&very_deep_values).0;
    let _ = clear_pair_latch_reserve_attempts();
    let single_deep_key = PersistentMapStore::from_pairs_with_semantic_workspace_limit(
        domains.vm.clone(),
        vec![(very_deep_key, small(504))],
        MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES,
    )
    .unwrap();
    assert_eq!(single_deep_key.len(), 1);
    assert_eq!(clear_pair_latch_reserve_attempts(), 0);

    let mut loser_bound_indices = Vec::with_capacity(1);
    let mut loser_bound_scratch = [0; 1];
    assert_eq!(
        prepare_semantic_pair_bounds(
            &[(0, 1)],
            &[
                SemanticRootSignature {
                    object_count: 1,
                    max_object_arity: 2,
                    ..SemanticRootSignature::default()
                },
                SemanticRootSignature {
                    object_count: usize::MAX,
                    max_object_arity: usize::MAX,
                    ..SemanticRootSignature::default()
                },
            ],
            &mut loser_bound_indices,
            &mut loser_bound_scratch,
        )
        .unwrap(),
        (0, 0)
    );
    let mut overflow_bound_indices = Vec::with_capacity(2);
    let mut overflow_bound_scratch = [0; 2];
    assert_eq!(
        prepare_semantic_pair_bounds(
            &[(0, 0), (1, 1)],
            &[
                SemanticRootSignature {
                    object_count: usize::MAX,
                    max_object_arity: 1,
                    ..SemanticRootSignature::default()
                },
                SemanticRootSignature {
                    object_count: 2,
                    max_object_arity: 1,
                    ..SemanticRootSignature::default()
                },
            ],
            &mut overflow_bound_indices,
            &mut overflow_bound_scratch,
        )
        .unwrap_err(),
        PersistentMapRejection::CounterOverflow
    );
}

#[test]
fn nested_workspace_latch_and_peak_accounting_are_exact() {
    let mut empty = PersistentSemanticWorkspace::default();
    arm_semantic_reserve_fault(0);
    empty
        .finish_bulk_preparation(
            0,
            0,
            NestedSemanticBounds::default(),
            MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES,
        )
        .unwrap();
    assert_eq!(clear_semantic_reserve_fault(), (true, 0));
    assert_eq!(empty.nested_stores.capacity(), 0);
    assert_eq!(empty.prepared_hash_tasks.capacity(), 0);
    assert_eq!(empty.prepared_hash_visits.capacity(), 0);
    assert_eq!(empty.prepared_pair_tasks.capacity(), 0);
    assert_eq!(empty.prepared_pair_seen.capacity(), 0);

    let domains = TestDomains::new();
    let inner = PersistentMapStore::from_hamt_pairs_last_wins(
        domains.vm.clone(),
        vec![(small(1), small(10)), (small(2), small(20))],
    )
    .unwrap()
    .into_nested_root(&domains.vm)
    .unwrap();
    let mut workspace = PersistentSemanticWorkspace::default();
    workspace.hash_root(&FixedMapKeyState, &inner).unwrap();
    let first_peak = workspace.work().scratch_peak_known_payload_bytes;
    let first_edge_peak = workspace.work().nested_store_edge_peak;
    assert!(first_peak > 0);
    workspace.hash_root(&FixedMapKeyState, &inner).unwrap();
    assert_eq!(
        workspace.work().scratch_peak_known_payload_bytes,
        first_peak
    );
    assert_eq!(workspace.work().nested_store_edge_peak, first_edge_peak);

    let nested_key = |seed: i64| {
        let leaf = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(small(seed), small(seed * 10))],
        )
        .unwrap()
        .into_nested_root(&domains.vm)
        .unwrap();
        PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(small(0), leaf), (small(1), small(seed))],
        )
        .unwrap()
        .into_nested_root(&domains.vm)
        .unwrap()
    };
    let keys = (2_i64..10).map(&nested_key).collect::<Vec<_>>();
    let mut bulk_workspace = PersistentSemanticWorkspace::default();
    let mut hashes = Vec::new();
    let mut signatures = Vec::new();
    for key in &keys {
        let (hash, signature) = bulk_workspace
            .hash_root_with_signature(&FixedMapKeyState, key)
            .unwrap();
        hashes.push(hash);
        signatures.push(signature);
    }
    let selected = (0..keys.len())
        .map(|index| (index, index))
        .collect::<Vec<_>>();
    let mut indices = Vec::with_capacity(keys.len());
    let mut scratch = vec![0; keys.len()];
    let pair_bounds =
        prepare_semantic_pair_bounds(&selected, &signatures, &mut indices, &mut scratch).unwrap();
    let nested_bounds = prepare_nested_semantic_bounds(&selected, &signatures).unwrap();
    let maximum_stores = signatures
        .iter()
        .map(|signature| signature.nested_store_count)
        .max()
        .unwrap();
    assert_eq!(nested_bounds.store_count, maximum_stores * 2);
    assert_eq!(nested_bounds.store_count, 4);
    bulk_workspace
        .finish_bulk_preparation(
            pair_bounds.0,
            pair_bounds.1,
            nested_bounds,
            MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES,
        )
        .unwrap();
    let mut route_order = (0..keys.len()).collect::<Vec<_>>();
    route_order.sort_by_key(|index| hashes[*index]);
    assert_ne!(route_order, (0..keys.len()).collect::<Vec<_>>());
    arm_semantic_reserve_fault(0);
    for pair in keys.windows(2) {
        assert_eq!(
            bulk_workspace.compare_roots(&pair[0], &pair[1]).unwrap(),
            Ordering::Less
        );
    }
    assert_eq!(clear_semantic_reserve_fault(), (true, 0));
    let store = PersistentMapStore::from_hamt_pairs_last_wins(
        domains.vm.clone(),
        keys.into_iter()
            .enumerate()
            .map(|(index, key)| (key, small(i64::try_from(index).unwrap())))
            .collect(),
    )
    .unwrap();
    assert_eq!(store.len(), 8);

    let rejected_pairs = (20_i64..24)
        .enumerate()
        .map(|(index, seed)| (nested_key(seed), small(i64::try_from(index).unwrap())))
        .collect::<Vec<_>>();
    let source_ptr = rejected_pairs.as_ptr();
    let source_capacity = rejected_pairs.capacity();
    let source_identities = rejected_pairs
        .iter()
        .map(|(key, _)| {
            key.nested_store_edge()
                .expect("bulk source key is nested")
                .identity()
        })
        .collect::<Vec<_>>();
    let failure = PersistentMapStore::from_pairs_with_semantic_workspace_limit(
        domains.vm.clone(),
        rejected_pairs,
        0,
    )
    .err()
    .expect("disjoint nested bulk must exceed a zero workspace limit");
    let (cause, returned) = failure.into_parts();
    assert!(matches!(
        &cause,
        PersistentMapRejection::SemanticWorkspaceLimit { limit: Some(limit) }
            if limit.required_nested_store_slots > 0
                && limit.required_nested_entry_slots > 0
                && limit.configured_known_payload_bytes == 0
    ));
    assert_eq!(returned.as_ptr(), source_ptr);
    assert_eq!(returned.capacity(), source_capacity);
    assert!(
        returned
            .iter()
            .map(|(key, _)| {
                key.nested_store_edge()
                    .expect("returned bulk source key stays nested")
                    .identity()
            })
            .collect::<Vec<_>>()
            == source_identities
    );
}

#[test]
fn copied_hamt_words_accepts_original_nested_map_key() {
    let domains = TestDomains::new();
    let inner_pairs = (0_i64..33).map(|i| (small(i), small(i + 100))).collect();
    let nested_key = PersistentMapStore::from_hamt_pairs_last_wins(domains.vm.clone(), inner_pairs)
        .unwrap()
        .into_nested_root(&domains.vm)
        .unwrap();
    let mut outer_pairs = (0_i64..32)
        .map(|i| (small(i), small(i + 200)))
        .collect::<Vec<_>>();
    outer_pairs.push((nested_key, small(999)));
    let outer =
        PersistentMapStore::from_hamt_pairs_last_wins(domains.vm.clone(), outer_pairs).unwrap();
    assert!(outer.flat_copy_hamt_words(std::iter::empty()).unwrap() > 0);
}

#[test]
fn internal_hash_collision_cons_matches_ordinary_list_tails() {
    // The Entry cons stream is controlled against independently projected
    // ordinary lists. The complete map digest below checks source identity;
    // it is not a separate oracle for collision tuple child scheduling.
    let domains = TestDomains::new();
    let hash_map = |list: PersistentRoot| {
        let mut rows = vec![
            PreplannedRow::new(MapKeyHash64::from_raw(0), small(1), list),
            PreplannedRow::new(MapKeyHash64::from_raw(0), small(2), small(20)),
        ];
        rows.extend((3_i64..34).map(|i| {
            PreplannedRow::new(MapKeyHash64::from_raw(i as u64), small(i), small(i * 10))
        }));
        let mut builder = PersistentSemanticWorkspace::default();
        let map = match OtpHamtMap::build_preplanned(rows, &PersistentSemantics, &mut builder) {
            Ok(map) => map,
            Err(_) => panic!("preplanned full-hash collision must build"),
        };
        let root = PersistentMapStore {
            vm: domains.vm.clone(),
            map,
            order_lineage: PersistentMapOrderLineage::HamtDynamic,
        }
        .into_nested_root(&domains.vm)
        .unwrap();
        let mut workspace = PersistentSemanticWorkspace::default();
        workspace.prepare_nested_maps(&[&root], None).unwrap();
        let source = workspace.prepared_source(&root).unwrap();
        let entry = root
            .nested_store_edge()
            .unwrap()
            .store()
            .map
            .iter()
            .find(|entry| {
                entry
                    .key()
                    .as_inline()
                    .and_then(PortableImmediate::as_small)
                    == Some(1)
            })
            .unwrap();
        let cons_hash =
            super::super::otp_internal_hash::otp_internal_hash_collision_cons_only_source(
                &source, entry,
            )
            .unwrap();
        let map_hash = super::super::otp_internal_hash::otp_internal_hash_source(
            &source,
            source.root_value().unwrap(),
        )
        .unwrap();
        (map_hash, cons_hash)
    };
    let (ordinary, _) = domains.proper_list(&[1, 2, 3]);
    let ordinary_source = PersistentRootSemanticSource::new(&ordinary).unwrap();
    let ordinary_hash = super::super::otp_internal_hash::otp_internal_hash_source(
        &ordinary_source,
        ordinary_source.root_value().unwrap(),
    )
    .unwrap();
    let (first, _) = domains.proper_list(&[2, 3]);
    let (second, _) = domains.proper_list(&[2, 3]);
    let (first_map, first_cons) = hash_map(first);
    let (second_map, second_cons) = hash_map(second);
    assert_eq!(first_cons, ordinary_hash);
    assert_eq!(second_cons, ordinary_hash);
    assert_eq!(first_map, second_map);

    let (ordinary_improper, _) = domains.improper_list(1, 19);
    let improper_source = PersistentRootSemanticSource::new(&ordinary_improper).unwrap();
    let improper_hash = super::super::otp_internal_hash::otp_internal_hash_source(
        &improper_source,
        improper_source.root_value().unwrap(),
    )
    .unwrap();
    let (_, collision_improper_hash) = hash_map(small(19));
    assert_eq!(collision_improper_hash, improper_hash);
}

#[test]
fn semantic_workspace_limit_precedes_reserve_and_returns_exact_bulk_source() {
    let domains = TestDomains::new();

    let _ = clear_pair_latch_reserve_attempts();
    let inline_pairs = vec![(small(1), small(2)), (small(3), small(4))];
    let inline_ptr = inline_pairs.as_ptr();
    let inline_capacity = inline_pairs.capacity();
    let inline_error = PersistentMapStore::from_pairs_with_semantic_workspace_limit(
        domains.vm.clone(),
        inline_pairs,
        0,
    )
    .err()
    .unwrap();
    let (inline_cause, inline_pairs) = inline_error.into_parts();
    let display = inline_cause.to_string();
    assert!(matches!(
        &inline_cause,
        PersistentMapRejection::SemanticWorkspaceLimit { limit: Some(limit) }
            if matches!(
                **limit,
                PersistentSemanticWorkspaceLimit {
                    required_pair_visits: 0,
                    required_task_slots: 1,
                    required_nested_store_slots: 0,
                    required_nested_entry_slots: 0,
                    required_nested_dependency_slots: 0,
                    configured_known_payload_bytes: 0,
                    ..
                }
            )
    ));
    assert!(display.contains("nested Store slots"));
    assert!(display.contains("nested dependency slots"));
    assert_eq!(inline_pairs.as_ptr(), inline_ptr);
    assert_eq!(inline_pairs.capacity(), inline_capacity);
    assert_eq!(clear_pair_latch_reserve_attempts(), 0);
    drop(inline_pairs);

    let (key, key_probe) = domains.tuple_of_smalls(&[1]);
    let (value, value_probe) = domains.tuple_of_smalls(&[2]);
    let (second_key, second_key_probe) = domains.tuple_of_smalls(&[3]);
    let (second_value, second_value_probe) = domains.tuple_of_smalls(&[4]);
    let pairs = vec![(key, value), (second_key, second_value)];
    let source_ptr = pairs.as_ptr();
    let source_capacity = pairs.capacity();
    let error =
        PersistentMapStore::from_pairs_with_semantic_workspace_limit(domains.vm.clone(), pairs, 0)
            .err()
            .unwrap();
    let (cause, pairs) = error.into_parts();
    assert!(
        matches!(
            &cause,
            PersistentMapRejection::SemanticWorkspaceLimit { limit: Some(limit) }
                if matches!(
                    **limit,
                    PersistentSemanticWorkspaceLimit {
                        required_pair_visits: 3,
                        required_task_slots: 2,
                        required_nested_store_slots: 0,
                        required_nested_entry_slots: 0,
                        required_nested_dependency_slots: 0,
                        required_known_payload_bytes,
                        configured_known_payload_bytes: 0,
                        ..
                    } if required_known_payload_bytes > 0
                )
        ),
        "unexpected semantic workspace rejection: {cause:?}"
    );
    assert_eq!(pairs.as_ptr(), source_ptr);
    assert_eq!(pairs.capacity(), source_capacity);
    assert_eq!(pairs[0].0.fragment_backing_strong_count(), Some(1));
    assert_eq!(pairs[0].1.fragment_backing_strong_count(), Some(1));
    assert_eq!(pairs[1].0.fragment_backing_strong_count(), Some(1));
    assert_eq!(pairs[1].1.fragment_backing_strong_count(), Some(1));
    drop(pairs);
    assert!(key_probe.upgrade().is_none());
    assert!(value_probe.upgrade().is_none());
    assert!(second_key_probe.upgrade().is_none());
    assert!(second_value_probe.upgrade().is_none());

    let normal = PersistentMapStore::from_hamt_pairs_last_wins(
        domains.vm.clone(),
        vec![(small(1), small(2)), (small(3), small(4))],
    )
    .unwrap();
    assert_eq!(normal.len(), 2);
    // The strict-order comparison prepared the one scalar pair-task slot,
    // so latching the successful bound requires no additional reserve.
    assert_eq!(clear_pair_latch_reserve_attempts(), 0);
}

#[test]
fn typed_oracle_matches_independent_semantic_adapter() {
    let domains = TestDomains::new();
    let (fragment, _) = domains.dag_tuple(true);
    let persistent = PersistentRootSemanticSource::new(&fragment).unwrap();
    let oracle_shared = IndependentSemanticSource::dag_tuple(true);
    let oracle_duplicated = IndependentSemanticSource::dag_tuple(false);
    let routing = FixedMapKeyState;

    assert!(exact_semantic_equal(&persistent, &oracle_shared).unwrap().0);
    assert!(
        exact_semantic_equal(&persistent, &oracle_duplicated)
            .unwrap()
            .0
    );
    assert_eq!(
        exact_semantic_hash(&routing, &persistent).unwrap().0,
        exact_semantic_hash(&routing, &oracle_shared).unwrap().0
    );
    assert_eq!(
        exact_semantic_hash(&routing, &persistent).unwrap().0,
        exact_semantic_hash(&routing, &oracle_duplicated).unwrap().0
    );

    for oracle in [
        IndependentSemanticSource {
            nodes: vec![IndependentNode::Small(9)],
            root: 0,
        },
        IndependentSemanticSource {
            nodes: vec![IndependentNode::Atom(Atom::known("semantic_adapter_atom"))],
            root: 0,
        },
        IndependentSemanticSource {
            nodes: vec![IndependentNode::Nil],
            root: 0,
        },
    ] {
        let persistent_root = match &oracle.nodes[0] {
            IndependentNode::Small(value) => small(*value),
            IndependentNode::Atom(atom) => {
                PersistentRoot::inline(PortableImmediate::atom(atom.clone()))
            }
            IndependentNode::Nil => nil(),
            IndependentNode::BigInt(_)
            | IndependentNode::Float(_)
            | IndependentNode::LocalIdentity(_)
            | IndependentNode::Binary { .. }
            | IndependentNode::Tuple(_)
            | IndependentNode::Cons(_) => unreachable!(),
        };
        let persistent = PersistentRootSemanticSource::new(&persistent_root).unwrap();
        assert!(exact_semantic_equal(&persistent, &oracle).unwrap().0);
        assert_eq!(
            exact_semantic_hash(&routing, &persistent).unwrap().0,
            exact_semantic_hash(&routing, &oracle).unwrap().0
        );
    }
}

#[test]
fn persistent_map_local_magic_refs_retain_payload_exactly() {
    let domains = TestDomains::new();
    let stored_drops = Arc::new(AtomicUsize::new(0));
    let stored_saves = Arc::new(AtomicUsize::new(0));
    let incoming_drops = Arc::new(AtomicUsize::new(0));
    let incoming_saves = Arc::new(AtomicUsize::new(0));
    let identity = domains.vm.mint_ref_words(&[7, 11, 13]).unwrap();
    let (stored_payload, stored_program) =
        tracked_magic_payload(Arc::clone(&stored_drops), Arc::clone(&stored_saves));
    let (key, key_probe) = domains.magic_ref(identity.clone(), stored_payload);
    assert_eq!(stored_program.strong_count(), 1);
    let (ordinary, ordinary_probe) = domains.local_ref(identity.ids());
    let independent = IndependentSemanticSource {
        nodes: vec![IndependentNode::LocalIdentity(
            SemanticLocalIdentity::reference(identity.ids()).unwrap(),
        )],
        root: 0,
    };
    let key_source = PersistentRootSemanticSource::new(&key).unwrap();
    assert!(exact_semantic_equal(&key_source, &independent).unwrap().0);
    assert_eq!(
        exact_semantic_compare(&key_source, &independent).unwrap().0,
        Ordering::Equal
    );
    assert_eq!(
        exact_semantic_hash(&FixedMapKeyState, &key_source)
            .unwrap()
            .0,
        exact_semantic_hash(&FixedMapKeyState, &independent)
            .unwrap()
            .0
    );
    assert!(semantic_equal(&key, &ordinary).unwrap().0);
    assert_eq!(
        semantic_compare(&key, &ordinary).unwrap().0,
        Ordering::Equal
    );
    assert_eq!(
        semantic_hash(&FixedMapKeyState, &key).unwrap().0,
        semantic_hash(&FixedMapKeyState, &ordinary).unwrap().0
    );

    let first =
        PersistentMapStore::from_hamt_pairs_last_wins(domains.vm.clone(), vec![(key, small(1))])
            .unwrap();
    assert_small(
        first
            .scope(&domains.vm)
            .unwrap()
            .get(&ordinary)
            .unwrap()
            .0
            .unwrap()
            .value(),
        1,
    );
    let (incoming_payload, incoming_program) =
        tracked_magic_payload(Arc::clone(&incoming_drops), Arc::clone(&incoming_saves));
    let (incoming, incoming_probe) = domains.magic_ref(identity.clone(), incoming_payload);
    assert_eq!(incoming_program.strong_count(), 1);
    let replaced = first
        .scope(&domains.vm)
        .unwrap()
        .put(incoming, small(2))
        .unwrap();
    assert!(replaced.report.replaced);
    assert_small(
        replaced
            .store
            .scope(&domains.vm)
            .unwrap()
            .get(&ordinary)
            .unwrap()
            .0
            .unwrap()
            .value(),
        2,
    );
    let ordered = replaced
        .store
        .scope(&domains.vm)
        .unwrap()
        .materialize_beam_key_order()
        .unwrap()
        .0;
    let (peer_key, peer_probe) = domains.local_ref(identity.ids());
    let peer = PersistentMapStore::from_hamt_pairs_last_wins(
        domains.vm.clone(),
        vec![(peer_key, small(2))],
    )
    .unwrap();
    assert_eq!(
        replaced
            .store
            .scope(&domains.vm)
            .unwrap()
            .compare_store_exact(&peer)
            .unwrap()
            .0,
        Ordering::Equal
    );
    let removed = replaced
        .store
        .scope(&domains.vm)
        .unwrap()
        .remove(&ordinary)
        .unwrap();
    assert!(removed.report.removed);
    assert!(removed.store.is_empty());
    assert_eq!(stored_program.strong_count(), 1);
    assert_eq!(incoming_program.strong_count(), 1);
    assert_eq!(stored_saves.load(AtomicOrdering::Relaxed), 0);
    assert_eq!(incoming_saves.load(AtomicOrdering::Relaxed), 0);

    drop((first, replaced, removed, ordered, peer));
    assert!(key_probe.upgrade().is_none());
    assert!(incoming_probe.upgrade().is_none());
    assert_eq!(stored_program.strong_count(), 0);
    assert_eq!(incoming_program.strong_count(), 0);
    assert_eq!(stored_drops.load(AtomicOrdering::Relaxed), 1);
    assert_eq!(incoming_drops.load(AtomicOrdering::Relaxed), 1);
    drop(ordinary);
    assert!(ordinary_probe.upgrade().is_none());
    assert!(peer_probe.upgrade().is_none());
}

#[test]
fn persistent_map_local_magic_shells_order_nested_and_accounting_are_exact() {
    let domains = TestDomains::new();
    let cases: &[&[u32]] = &[
        &[0],
        &[7, 0],
        &[7, 11, 3],
        &[7, 1 << 16, 3],
        &[7, 1 << 17, 3],
        &[7, (1 << 16) | (1 << 17), 3],
        &[7, 11, 3, 5],
        &[1, 1 << 16, 3, 0x43, 0],
        &[(1 << 18) - 1, 11, 3, 5, 9],
    ];
    for words in cases {
        let identity = crate::Ref::from_internal(domains.vm.clone(), words);
        let (magic, magic_probe) =
            domains.magic_ref(identity.clone(), MagicPayload::new(Arc::new(words.len())));
        let (ordinary, ordinary_probe) = domains.local_ref(words);
        assert!(semantic_equal(&magic, &ordinary).unwrap().0);
        assert_eq!(
            semantic_compare(&magic, &ordinary).unwrap().0,
            Ordering::Equal
        );
        assert_eq!(
            semantic_hash(&FixedMapKeyState, &magic).unwrap().0,
            semantic_hash(&FixedMapKeyState, &ordinary).unwrap().0
        );
        drop((magic, ordinary));
        assert!(magic_probe.upgrade().is_none());
        assert!(ordinary_probe.upgrade().is_none());
    }

    let (short, short_probe) = domains.magic_ref(
        crate::Ref::from_internal(domains.vm.clone(), &[7, 11, 3]),
        MagicPayload::new(Arc::new(1_u8)),
    );
    let (trailing, trailing_probe) = domains.magic_ref(
        crate::Ref::from_internal(domains.vm.clone(), &[7, 11, 3, 0, 0]),
        MagicPayload::new(Arc::new(2_u8)),
    );
    assert!(semantic_equal(&short, &trailing).unwrap().0);
    assert_eq!(
        semantic_compare(&short, &trailing).unwrap().0,
        Ordering::Equal
    );
    let (low_first_high_second, first_probe) = domains.magic_ref(
        crate::Ref::from_internal(domains.vm.clone(), &[1, 2]),
        MagicPayload::new(Arc::new(3_u8)),
    );
    let (high_first_low_second, second_probe) = domains.magic_ref(
        crate::Ref::from_internal(domains.vm.clone(), &[2, 1]),
        MagicPayload::new(Arc::new(4_u8)),
    );
    assert_eq!(
        semantic_compare(&low_first_high_second, &high_first_low_second)
            .unwrap()
            .0,
        Ordering::Greater,
        "MagicRef inherits OTP's normalized high-word-first Ref order"
    );
    drop((
        short,
        trailing,
        low_first_high_second,
        high_first_low_second,
    ));
    for probe in [short_probe, trailing_probe, first_probe, second_probe] {
        assert!(probe.upgrade().is_none());
    }

    let identity = domains.vm.mint_ref_words(&[41, 43, 47]).unwrap();
    let (tuple, tuple_probe) =
        domains.tuple_with_magic_ref(identity.clone(), MagicPayload::new(Arc::new(5_u8)));
    let (cons, cons_probe) =
        domains.cons_with_magic_ref(identity.clone(), MagicPayload::new(Arc::new(6_u8)));
    let (record, record_probe) =
        domains.native_record_with_magic_ref(identity.clone(), MagicPayload::new(Arc::new(7_u8)));
    let (direct, direct_probe) =
        domains.magic_ref(identity.clone(), MagicPayload::new(Arc::new(8_u8)));
    let expected_bytes = [&tuple, &cons, &record, &direct]
        .into_iter()
        .map(|root| root.retained_fragment_requested_bytes())
        .sum::<u64>();
    let expected_allocations = [&tuple, &cons, &record, &direct]
        .into_iter()
        .map(|root| root.retained_fragment_requested_allocations())
        .sum::<u64>();
    let store = PersistentMapStore::from_hamt_pairs_last_wins(
        domains.vm.clone(),
        vec![(tuple, cons), (record, direct)],
    )
    .unwrap();
    let observation = store.observe().unwrap();
    assert_eq!(observation.fragment_roots, 4);
    assert_eq!(observation.fragment_requested_bytes, expected_bytes);
    assert_eq!(
        observation.fragment_requested_allocations,
        expected_allocations
    );
    let leases = store.observe().unwrap();
    assert_eq!(
        (
            leases.binary_lease_retained_words,
            leases.binary_lease_count
        ),
        (0, 0)
    );
    let (tuple_query, tuple_query_probe) =
        domains.tuple_with_magic_ref(identity.clone(), MagicPayload::new(Arc::new(9_u8)));
    let (record_query, record_query_probe) =
        domains.native_record_with_magic_ref(identity, MagicPayload::new(Arc::new(10_u8)));
    assert!(
        store
            .scope(&domains.vm)
            .unwrap()
            .get(&tuple_query)
            .unwrap()
            .0
            .is_some()
    );
    assert!(
        store
            .scope(&domains.vm)
            .unwrap()
            .get(&record_query)
            .unwrap()
            .0
            .is_some()
    );
    let ordered = store
        .scope(&domains.vm)
        .unwrap()
        .materialize_beam_key_order()
        .unwrap();
    assert_eq!(ordered.0.rows().len(), 2);
    assert_eq!(ordered.1.retained_fragment_root_edges, 4);
    assert_eq!(ordered.1.retained_fragment_requested_bytes, expected_bytes);
    drop((tuple_query, record_query, ordered, store));
    for probe in [
        tuple_probe,
        cons_probe,
        record_probe,
        direct_probe,
        tuple_query_probe,
        record_query_probe,
    ] {
        assert!(probe.upgrade().is_none());
    }
}

#[test]
fn persistent_map_local_magic_external_foreign_and_collision_boundaries_are_exact() {
    let domains = TestDomains::new();
    let empty = PersistentMapStore::new_hamt_dynamic(domains.vm.clone());
    let external_drops = Arc::new(AtomicUsize::new(0));
    let external_saves = Arc::new(AtomicUsize::new(0));
    let (external_payload, external_program) =
        tracked_magic_payload(Arc::clone(&external_drops), Arc::clone(&external_saves));
    let external_identity =
        crate::Ref::external(domains.vm.mint_ref_words(&[67, 71, 73]).unwrap().to_erly());
    let (external, external_probe) = domains.magic_ref(external_identity, external_payload);
    let failure = empty
        .scope(&domains.vm)
        .unwrap()
        .put(external, small(1))
        .err()
        .unwrap();
    assert_eq!(
        failure.cause(),
        &PersistentMapRejection::ExternalIdentityProvenance
    );
    let (_, external, value) = failure.into_parts();
    assert!(empty.is_empty());
    assert_eq!(external_program.strong_count(), 1);
    assert_eq!(external_saves.load(AtomicOrdering::Relaxed), 0);
    drop((external, value));
    assert!(external_probe.upgrade().is_none());
    assert_eq!(external_program.strong_count(), 0);
    assert_eq!(external_drops.load(AtomicOrdering::Relaxed), 1);

    let foreign = TestDomains::new();
    let foreign_drops = Arc::new(AtomicUsize::new(0));
    let foreign_saves = Arc::new(AtomicUsize::new(0));
    let (foreign_payload, foreign_program) =
        tracked_magic_payload(Arc::clone(&foreign_drops), Arc::clone(&foreign_saves));
    let failure = domains
        .fragment_domain
        .begin_magic_source(
            foreign.vm.mint_ref_words(&[79, 83, 89]).unwrap(),
            foreign_payload,
        )
        .err()
        .unwrap();
    assert_eq!(
        failure.rejection,
        FragmentMagicSourceRejection::ForeignInternal
    );
    let (foreign_identity, foreign_payload) = failure.into_parts();
    assert_eq!(foreign_program.strong_count(), 1);
    assert_eq!(foreign_saves.load(AtomicOrdering::Relaxed), 0);
    drop((foreign_identity, foreign_payload));
    assert_eq!(foreign_program.strong_count(), 0);
    assert_eq!(foreign_drops.load(AtomicOrdering::Relaxed), 1);

    let deferred_drops = Arc::new(AtomicUsize::new(0));
    let deferred_saves = Arc::new(AtomicUsize::new(0));
    let (deferred_payload, deferred_program) =
        tracked_magic_payload(Arc::clone(&deferred_drops), Arc::clone(&deferred_saves));
    let (deferred_key, deferred_key_probe) = domains.magic_ref(
        domains.vm.mint_ref_words(&[97, 101]).unwrap(),
        deferred_payload,
    );
    let (fault_value, fault_value_probe) = domains.native_record_with_binary_value();
    let empty = PersistentMapStore::new_hamt_dynamic(domains.vm.clone());
    arm_fault(PersistentMapFault::BeforeKernelMutation);
    let failure = empty
        .scope(&domains.vm)
        .unwrap()
        .put(deferred_key, fault_value)
        .err()
        .unwrap();
    assert_eq!(
        failure.cause(),
        &PersistentMapRejection::fault_injected(PersistentMapFault::BeforeKernelMutation)
    );
    let (_, deferred_key, fault_value) = failure.into_parts();
    assert!(empty.is_empty());
    assert_eq!(deferred_program.strong_count(), 1);
    assert_eq!(deferred_saves.load(AtomicOrdering::Relaxed), 0);
    assert!(deferred_key_probe.upgrade().is_some());
    assert!(fault_value_probe.upgrade().is_some());
    drop((deferred_key, fault_value));
    assert!(deferred_key_probe.upgrade().is_none());
    assert!(fault_value_probe.upgrade().is_none());
    assert_eq!(deferred_program.strong_count(), 0);
    assert_eq!(deferred_drops.load(AtomicOrdering::Relaxed), 1);

    let mut collision_probes = Vec::new();
    let mut rows = Vec::new();
    for (index, word) in [1_u32, 2, 3].into_iter().enumerate() {
        let (root, probe) = domains.magic_ref(
            domains.vm.mint_ref_words(&[word]).unwrap(),
            MagicPayload::new(Arc::new(index)),
        );
        collision_probes.push(probe);
        rows.push(PreplannedRow::new(
            MapKeyHash64::from_raw(37),
            root,
            small(i64::try_from((index + 1) * 10).unwrap()),
        ));
    }
    let mut workspace = PersistentSemanticWorkspace::default();
    let map = OtpHamtMap::build_preplanned(rows, &PersistentSemantics, &mut workspace)
        .unwrap_or_else(|_| panic!("forced MagicRef collision store must build"));
    let collision = PersistentMapStore {
        vm: domains.vm.clone(),
        order_lineage: raw_hamt_order_lineage(),
        map,
    };
    assert_eq!(collision.observe().unwrap().maximum_collision_width, 3);
    let ordered = collision
        .scope(&domains.vm)
        .unwrap()
        .materialize_beam_key_order()
        .unwrap()
        .0;
    assert_eq!(
        ordered
            .rows()
            .iter()
            .map(|(_, value)| value.as_inline().unwrap().as_small().unwrap())
            .collect::<Vec<_>>(),
        vec![10, 20, 30]
    );
    drop((ordered, collision));
    for probe in collision_probes {
        assert!(probe.upgrade().is_none());
    }
}

#[test]
fn persistent_map_local_magic_miri_fault_and_retirement_matrix() {
    let domains = TestDomains::new();
    let empty = PersistentMapStore::new_hamt_dynamic(domains.vm.clone());
    let key_drops = Arc::new(AtomicUsize::new(0));
    let key_saves = Arc::new(AtomicUsize::new(0));
    let value_drops = Arc::new(AtomicUsize::new(0));
    let value_saves = Arc::new(AtomicUsize::new(0));
    let (key_payload, key_program) =
        tracked_magic_payload(Arc::clone(&key_drops), Arc::clone(&key_saves));
    let (value_payload, value_program) =
        tracked_magic_payload(Arc::clone(&value_drops), Arc::clone(&value_saves));
    let (fault_key, fault_key_probe) =
        domains.magic_ref(domains.vm.mint_ref_words(&[103, 107]).unwrap(), key_payload);
    let (fault_value, fault_value_probe) = domains.native_record_with_magic_ref(
        domains.vm.mint_ref_words(&[109, 113]).unwrap(),
        value_payload,
    );
    arm_fault(PersistentMapFault::BeforeKernelMutation);
    let failure = empty
        .scope(&domains.vm)
        .unwrap()
        .put(fault_key, fault_value)
        .err()
        .unwrap();
    assert_eq!(
        failure.cause(),
        &PersistentMapRejection::fault_injected(PersistentMapFault::BeforeKernelMutation)
    );
    let (_, fault_key, fault_value) = failure.into_parts();
    assert!(empty.is_empty());
    assert!(fault_key_probe.upgrade().is_some());
    assert!(fault_value_probe.upgrade().is_some());
    assert_eq!(key_program.strong_count(), 1);
    assert_eq!(value_program.strong_count(), 1);
    assert_eq!(key_saves.load(AtomicOrdering::Relaxed), 0);
    assert_eq!(value_saves.load(AtomicOrdering::Relaxed), 0);
    drop((fault_key, fault_value));
    assert!(fault_key_probe.upgrade().is_none());
    assert!(fault_value_probe.upgrade().is_none());
    assert_eq!(key_program.strong_count(), 0);
    assert_eq!(value_program.strong_count(), 0);
    assert_eq!(key_drops.load(AtomicOrdering::Relaxed), 1);
    assert_eq!(value_drops.load(AtomicOrdering::Relaxed), 1);

    let retained_drops = Arc::new(AtomicUsize::new(0));
    let retained_saves = Arc::new(AtomicUsize::new(0));
    let (retained_payload, retained_program) =
        tracked_magic_payload(Arc::clone(&retained_drops), Arc::clone(&retained_saves));
    let identity = domains.vm.mint_ref_words(&[127, 131, 137]).unwrap();
    let (key, key_probe) = domains.magic_ref(identity, retained_payload);
    let store =
        PersistentMapStore::from_hamt_pairs_last_wins(domains.vm.clone(), vec![(key, small(1))])
            .unwrap();
    let retained = store.clone();
    let cursor = store.cursor().unwrap();
    let materialization = store
        .scope(&domains.vm)
        .unwrap()
        .materialize_beam_key_order()
        .unwrap()
        .0;
    let (query, query_probe) = domains.local_ref(&[127, 131, 137]);
    let removed = store.scope(&domains.vm).unwrap().remove(&query).unwrap();
    assert!(removed.report.removed);
    assert!(removed.store.is_empty());
    assert_eq!(retained_program.strong_count(), 1);
    assert_eq!(retained_saves.load(AtomicOrdering::Relaxed), 0);
    drop((store, retained, removed, query));
    assert!(query_probe.upgrade().is_none());
    assert!(key_probe.upgrade().is_some());
    drop(cursor);
    assert!(key_probe.upgrade().is_some());
    drop(materialization);
    assert!(key_probe.upgrade().is_none());
    assert_eq!(retained_program.strong_count(), 0);
    assert_eq!(retained_drops.load(AtomicOrdering::Relaxed), 1);
}

#[test]
fn persistent_map_local_magic_hostile_payload_retirement_is_contained() {
    let domains = TestDomains::new();
    let hostile_drops = Arc::new(AtomicUsize::new(0));
    let (hostile, hostile_probe) = domains.magic_ref(
        domains.vm.mint_ref_words(&[139]).unwrap(),
        MagicPayload::new(Arc::new(HostilePersistentMapMagic(Arc::clone(
            &hostile_drops,
        )))),
    );
    let hostile_store = PersistentMapStore::from_hamt_pairs_last_wins(
        domains.vm.clone(),
        vec![(hostile, small(1))],
    )
    .unwrap();
    let outcome = catch_unwind(AssertUnwindSafe(|| drop(hostile_store)));
    assert!(outcome.is_ok());
    assert!(hostile_probe.upgrade().is_none());
    assert_eq!(hostile_drops.load(AtomicOrdering::Relaxed), 1);
}

#[test]
fn persistent_map_resource_fault_collision_foreign_and_hostile_retirement_are_exact() {
    let domains = TestDomains::new();
    let foreign = TestDomains::new();
    let empty = PersistentMapStore::new_hamt_dynamic(domains.vm.clone());
    let foreign_drops = Arc::new(AtomicUsize::new(0));
    let (foreign_root, foreign_probe) =
        foreign.resource(counted_resource(Arc::clone(&foreign_drops)));
    arm_semantic_reserve_fault(0);
    assert_eq!(
        empty
            .scope(&domains.vm)
            .unwrap()
            .get(&foreign_root)
            .err()
            .unwrap(),
        PersistentMapRejection::ForeignRoot
    );
    assert_eq!(clear_semantic_reserve_fault(), (true, 0));
    drop(foreign_root);
    assert!(foreign_probe.upgrade().is_none());
    assert_eq!(foreign_drops.load(AtomicOrdering::Relaxed), 1);

    let deferred_drops = Arc::new(AtomicUsize::new(0));
    let (resource_key, resource_probe) =
        domains.resource(counted_resource(Arc::clone(&deferred_drops)));
    let (fault_value, fault_probe) = domains.native_record_with_binary_value();
    arm_fault(PersistentMapFault::BeforeKernelMutation);
    let error = empty
        .scope(&domains.vm)
        .unwrap()
        .put(resource_key, fault_value)
        .err()
        .unwrap();
    assert_eq!(
        error.cause(),
        &PersistentMapRejection::fault_injected(PersistentMapFault::BeforeKernelMutation)
    );
    let (_, resource_key, fault_value) = error.into_parts();
    assert!(empty.is_empty());
    assert!(resource_probe.upgrade().is_some());
    assert!(fault_probe.upgrade().is_some());
    drop((resource_key, fault_value));
    assert!(resource_probe.upgrade().is_none());
    assert!(fault_probe.upgrade().is_none());
    assert_eq!(deferred_drops.load(AtomicOrdering::Relaxed), 1);

    let fault_drops = Arc::new(AtomicUsize::new(0));
    let (fault_key, fault_probe) = domains.resource(counted_resource(Arc::clone(&fault_drops)));
    arm_fault(PersistentMapFault::BeforeKernelMutation);
    let error = empty
        .scope(&domains.vm)
        .unwrap()
        .put(fault_key, small(1))
        .err()
        .unwrap();
    assert_eq!(
        error.cause(),
        &PersistentMapRejection::fault_injected(PersistentMapFault::BeforeKernelMutation)
    );
    let (_, fault_key, _) = error.into_parts();
    assert!(fault_probe.upgrade().is_some());
    drop(fault_key);
    assert!(fault_probe.upgrade().is_none());
    assert_eq!(fault_drops.load(AtomicOrdering::Relaxed), 1);

    let left_drops = Arc::new(AtomicUsize::new(0));
    let right_drops = Arc::new(AtomicUsize::new(0));
    let left_resource = counted_resource(Arc::clone(&left_drops));
    let right_resource = counted_resource(Arc::clone(&right_drops));
    let left_address = left_resource.as_ptr().addr();
    let right_address = right_resource.as_ptr().addr();
    assert_ne!(left_address, right_address);
    let (left, left_probe) = domains.resource(left_resource);
    let (right, right_probe) = domains.resource(right_resource);
    let rows = if left_address < right_address {
        vec![
            PreplannedRow::new(MapKeyHash64::from_raw(37), left, small(10)),
            PreplannedRow::new(MapKeyHash64::from_raw(37), right, small(20)),
        ]
    } else {
        vec![
            PreplannedRow::new(MapKeyHash64::from_raw(37), right, small(20)),
            PreplannedRow::new(MapKeyHash64::from_raw(37), left, small(10)),
        ]
    };
    let mut workspace = PersistentSemanticWorkspace::default();
    let map = match OtpHamtMap::build_preplanned(rows, &PersistentSemantics, &mut workspace) {
        Ok(map) => map,
        Err(error) => panic!(
            "forced Resource collision store must build: {:?}",
            error.cause()
        ),
    };
    let collision_store = PersistentMapStore {
        vm: domains.vm.clone(),
        order_lineage: raw_hamt_order_lineage(),
        map,
    };
    assert_eq!(
        collision_store.observe().unwrap().maximum_collision_width,
        2
    );
    drop(collision_store);
    assert!(left_probe.upgrade().is_none());
    assert!(right_probe.upgrade().is_none());
    assert_eq!(left_drops.load(AtomicOrdering::Relaxed), 1);
    assert_eq!(right_drops.load(AtomicOrdering::Relaxed), 1);

    let hostile_drops = Arc::new(AtomicUsize::new(0));
    let (hostile, hostile_probe) = domains.resource(hostile_resource(Arc::clone(&hostile_drops)));
    drop(hostile);
    assert!(hostile_probe.upgrade().is_none());
    assert_eq!(hostile_drops.load(AtomicOrdering::Relaxed), 1);
}

#[test]
fn persistent_map_resource_duplicate_update_cursor_and_remove_policies_are_exact() {
    let domains = TestDomains::new();
    let drops = Arc::new(AtomicUsize::new(0));
    let resource = counted_resource(Arc::clone(&drops));
    let pairs = vec![
        (domains.resource(resource.clone()).0, small(1)),
        (domains.resource(resource.clone()).0, small(2)),
    ];
    let store = PersistentMapStore::from_hamt_pairs_last_wins(domains.vm.clone(), pairs).unwrap();
    assert_eq!(store.len(), 1);
    let (query, query_probe) = domains.resource(resource.clone());
    assert_small(
        store
            .scope(&domains.vm)
            .unwrap()
            .get(&query)
            .unwrap()
            .0
            .unwrap()
            .value(),
        2,
    );
    let mut cursor = store.cursor().unwrap();
    assert_small(cursor.current().unwrap().1, 2);
    cursor.advance().unwrap();
    assert!(cursor.current().is_none());

    let duplicate_pairs = vec![
        (domains.resource(resource.clone()).0, small(3)),
        (domains.resource(resource.clone()).0, small(4)),
    ];
    let duplicate =
        PersistentMapStore::from_hamt_pairs_reject_duplicates(domains.vm.clone(), duplicate_pairs)
            .err()
            .unwrap();
    assert_eq!(duplicate.cause(), &PersistentMapRejection::DuplicateKey);
    drop(duplicate);

    let updated = store
        .scope(&domains.vm)
        .unwrap()
        .update_existing(domains.resource(resource.clone()).0, small(5))
        .unwrap();
    assert_small(
        updated
            .store
            .scope(&domains.vm)
            .unwrap()
            .get(&query)
            .unwrap()
            .0
            .unwrap()
            .value(),
        5,
    );
    let removed = updated
        .store
        .scope(&domains.vm)
        .unwrap()
        .remove(&query)
        .unwrap();
    assert!(removed.store.is_empty());
    drop((cursor, store, updated, removed, query));
    assert!(query_probe.upgrade().is_none());
    assert_eq!(drops.load(AtomicOrdering::Relaxed), 0);
    drop(resource);
    assert_eq!(drops.load(AtomicOrdering::Relaxed), 1);
}

#[test]
fn persistent_map_resource_miri_fault_and_version_retirement_matrix() {
    let domains = TestDomains::new();
    let drops = Arc::new(AtomicUsize::new(0));
    let resource = counted_resource(Arc::clone(&drops));
    let (key, key_probe) = domains.resource(resource.clone());
    let first =
        PersistentMapStore::from_hamt_pairs_last_wins(domains.vm.clone(), vec![(key, small(1))])
            .unwrap();
    let retained = first.clone();
    let (replacement, replacement_probe) = domains.resource(resource.clone());
    arm_fault(PersistentMapFault::BeforeKernelMutation);
    let error = first
        .scope(&domains.vm)
        .unwrap()
        .put(replacement, small(2))
        .err()
        .unwrap();
    let (_, replacement, _) = error.into_parts();
    assert!(replacement_probe.upgrade().is_some());
    drop(replacement);
    assert!(replacement_probe.upgrade().is_none());
    drop(first);
    assert!(key_probe.upgrade().is_some());
    drop(retained);
    assert!(key_probe.upgrade().is_none());
    assert_eq!(drops.load(AtomicOrdering::Relaxed), 0);
    drop(resource);
    assert_eq!(drops.load(AtomicOrdering::Relaxed), 1);
}

#[test]
fn detached_head_clone_preserves_flat_order() {
    let vm = VmIdentityDomain::new();
    let original = PersistentMapStore::from_flat_pairs_last_wins(
        vm.clone(),
        vec![
            (small(3), small(30)),
            (small(1), small(10)),
            (small(2), small(20)),
        ],
    )
    .unwrap();
    let cloned = original.clone_for_detach_head().unwrap();
    let (
        PersistentMapOrderLineage::Flat(original_order),
        PersistentMapOrderLineage::Flat(cloned_order),
    ) = (&original.order_lineage, &cloned.order_lineage)
    else {
        panic!("a detached wrapper preserves Flat lineage");
    };
    assert_eq!(original_order, cloned_order);
    assert_ne!(
        original_order.as_ptr(),
        cloned_order.as_ptr(),
        "the fresh wrapper owns its fallibly copied order"
    );
    let original_rows = original
        .scope(&vm)
        .unwrap()
        .materialize_beam_key_order()
        .unwrap()
        .0;
    let cloned_rows = cloned
        .scope(&vm)
        .unwrap()
        .materialize_beam_key_order()
        .unwrap()
        .0;
    let keys = |rows: &[(PersistentRoot, PersistentRoot)]| {
        rows.iter()
            .map(|(key, _)| key.as_inline().unwrap().as_small().unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(keys(original_rows.rows()), keys(cloned_rows.rows()));
}

#[test]
fn flat_lineage_mutations_and_hamt_transitions_are_exact() {
    let vm = VmIdentityDomain::new();
    let flat = PersistentMapStore::from_flat_pairs_last_wins(
        vm.clone(),
        vec![
            (small(3), small(30)),
            (small(1), small(10)),
            (small(2), small(20)),
        ],
    )
    .unwrap();
    assert!(matches!(
        flat.order_lineage,
        PersistentMapOrderLineage::Flat(_)
    ));
    let flat_observation = flat.observe().unwrap();
    assert_eq!(flat_observation.flat_order_lineage_stores, 1);
    assert_eq!(flat_observation.dynamic_order_lineage_stores, 0);
    assert!(flat_observation.order_lineage_capacity >= flat.len());
    assert_eq!(
        flat_observation.order_lineage_known_payload_bytes,
        u64::try_from(flat_observation.order_lineage_capacity * size_of::<usize>()).unwrap()
    );
    assert_eq!(flat_observation.order_lineage_known_allocations, 1);
    let inserted = flat
        .scope(&vm)
        .unwrap()
        .put(small(0), small(0))
        .unwrap()
        .store;
    let inserted_rows = inserted
        .scope(&vm)
        .unwrap()
        .materialize_beam_key_order()
        .unwrap()
        .0;
    assert_eq!(
        inserted_rows
            .rows()
            .iter()
            .map(|(key, _)| key.as_inline().unwrap().as_small().unwrap())
            .collect::<Vec<_>>(),
        [0, 1, 2, 3]
    );
    let replaced = inserted
        .scope(&vm)
        .unwrap()
        .put(small(2), small(200))
        .unwrap()
        .store;
    let removed = replaced
        .scope(&vm)
        .unwrap()
        .remove(&small(1))
        .unwrap()
        .store;
    assert_eq!(
        removed
            .scope(&vm)
            .unwrap()
            .materialize_beam_key_order()
            .unwrap()
            .0
            .rows()
            .iter()
            .map(|(key, _)| key.as_inline().unwrap().as_small().unwrap())
            .collect::<Vec<_>>(),
        [0, 2, 3]
    );

    let flat32 = PersistentMapStore::from_flat_pairs_last_wins(
        vm.clone(),
        (0..32).map(|key| (small(key), small(key))).collect(),
    )
    .unwrap();
    let hamt33 = flat32
        .scope(&vm)
        .unwrap()
        .put(small(32), small(32))
        .unwrap()
        .store;
    assert!(matches!(
        hamt33.order_lineage,
        PersistentMapOrderLineage::HamtDynamic
    ));
    let demoted32 = hamt33.scope(&vm).unwrap().remove(&small(31)).unwrap().store;
    assert!(matches!(
        demoted32.order_lineage,
        PersistentMapOrderLineage::Flat(_)
    ));
    assert_eq!(
        demoted32
            .scope(&vm)
            .unwrap()
            .materialize_beam_key_order()
            .unwrap()
            .0
            .rows()
            .iter()
            .map(|(key, _)| key.as_inline().unwrap().as_small().unwrap())
            .collect::<Vec<_>>(),
        (0..31).chain(core::iter::once(32)).collect::<Vec<_>>()
    );

    let flat33 = PersistentMapStore::from_flat_pairs_last_wins(
        vm.clone(),
        (0..33).map(|key| (small(key), small(key))).collect(),
    )
    .unwrap();
    assert!(matches!(
        flat33.order_lineage,
        PersistentMapOrderLineage::HamtDynamic
    ));
    let hamt1 =
        PersistentMapStore::from_hamt_pairs_last_wins(vm, vec![(small(1), small(1))]).unwrap();
    assert!(matches!(
        hamt1.order_lineage,
        PersistentMapOrderLineage::HamtDynamic
    ));
    let hamt_observation = hamt1.observe().unwrap();
    assert_eq!(hamt_observation.flat_order_lineage_stores, 0);
    assert_eq!(hamt_observation.dynamic_order_lineage_stores, 1);
    assert_eq!(hamt_observation.order_lineage_capacity, 0);
    assert_eq!(hamt_observation.order_lineage_known_payload_bytes, 0);
    assert_eq!(hamt_observation.order_lineage_known_allocations, 0);
}

#[test]
fn persistent_map_local_identity_miri_fault_and_retirement_matrix() {
    let domains = TestDomains::new();
    let empty = PersistentMapStore::new_hamt_dynamic(domains.vm.clone());
    let (fault_key, fault_key_probe) = domains.tuple_with_local_ref(&[89, 97]);
    let (fault_value, fault_value_probe) = domains.native_record_with_local_pid(101, 103);
    arm_fault(PersistentMapFault::BeforeKernelMutation);
    let fault = empty
        .scope(&domains.vm)
        .unwrap()
        .put(fault_key, fault_value)
        .err()
        .unwrap();
    assert_eq!(
        fault.cause(),
        &PersistentMapRejection::fault_injected(PersistentMapFault::BeforeKernelMutation)
    );
    let (_, fault_key, fault_value) = fault.into_parts();
    assert!(empty.is_empty());
    assert!(fault_key_probe.upgrade().is_some());
    assert!(fault_value_probe.upgrade().is_some());
    drop((fault_key, fault_value));
    assert!(fault_key_probe.upgrade().is_none());
    assert!(fault_value_probe.upgrade().is_none());

    let (key, key_probe) = domains.native_record_with_local_pid(101, 103);
    let (value, value_probe) = domains.cons_with_local_port(107);
    let store =
        PersistentMapStore::from_hamt_pairs_last_wins(domains.vm.clone(), vec![(key, value)])
            .unwrap();
    let (query, query_probe) = domains.native_record_with_local_pid(101, 103);
    assert!(
        store
            .scope(&domains.vm)
            .unwrap()
            .get(&query)
            .unwrap()
            .0
            .is_some()
    );
    let removed = store.scope(&domains.vm).unwrap().remove(&query).unwrap();
    assert!(removed.report.removed);
    assert!(removed.store.is_empty());
    assert!(key_probe.upgrade().is_some());
    assert!(value_probe.upgrade().is_some());
    drop((query, removed, store));
    assert!(query_probe.upgrade().is_none());
    assert!(key_probe.upgrade().is_none());
    assert!(value_probe.upgrade().is_none());
}

#[test]
fn scalar_root_preparation_uses_no_traversal_scratch_or_extra_work() {
    let source = |node| IndependentSemanticSource {
        nodes: vec![node],
        root: 0,
    };
    let integer = source(IndependentNode::Small(1));
    let float = source(IndependentNode::Float(1.0));
    let rounded_integer = source(IndependentNode::Small((1_i64 << 53) + 1));
    let rounded_float = source(IndependentNode::Float((1_u64 << 53) as f64));
    for (left, right, relation, expected) in [
        (&integer, &integer, SemanticEquality::Exact, true),
        (&integer, &float, SemanticEquality::Exact, false),
        (&integer, &float, SemanticEquality::Equivalent, true),
        (&float, &integer, SemanticEquality::Equivalent, true),
        (
            &rounded_integer,
            &rounded_float,
            SemanticEquality::Equivalent,
            false,
        ),
    ] {
        let (equal, work) =
            semantic_kernel::semantic_equal_with_limit(left, right, relation, 0).unwrap();
        assert_eq!(equal, expected);
        assert_eq!(work.exact_comparisons, 1);
        assert_eq!(work.scratch_peak_known_payload_bytes, 0);
        assert_eq!(work.equality_stack_capacity, 0);
        assert_eq!(work.equality_seen_capacity, 0);
    }
    let nil = source(IndependentNode::Nil);
    let atom = source(IndependentNode::Atom(Atom::known("ok")));
    let budget = SemanticWorkspaceBudget::new(0);
    for (left, right, expected) in [
        (&integer, &integer, Ordering::Equal),
        (&integer, &float, Ordering::Less),
        (&nil, &atom, Ordering::Greater),
        (&atom, &nil, Ordering::Less),
    ] {
        let (ordering, work) =
            exact_semantic_compare_using_budget(left, right, Some(&budget)).unwrap();
        assert_eq!(ordering, expected);
        assert_eq!(work.exact_comparisons, 1);
        assert_eq!(work.scratch_peak_known_payload_bytes, 0);
    }
    assert_eq!(budget.peak_known_payload_bytes.get(), 0);

    let dag = IndependentSemanticSource::dag_tuple(true);
    for (left, right) in [(&integer, &dag), (&dag, &integer), (&dag, &dag)] {
        assert!(matches!(
            semantic_kernel::semantic_equal_with_limit(left, right, SemanticEquality::Exact, 0),
            Err(PersistentMapRejection::SemanticWorkspaceLimit { .. })
        ));
        assert!(matches!(
            exact_semantic_compare_using_budget(left, right, Some(&budget)),
            Err(PersistentMapRejection::SemanticWorkspaceLimit { .. })
        ));
    }
    // Projection errors precede scratch admission, even at a zero cap.
    let malformed = IndependentSemanticSource {
        nodes: vec![],
        root: 0,
    };
    for (left, right) in [(&malformed, &integer), (&integer, &malformed)] {
        assert_eq!(
            semantic_kernel::semantic_equal_with_limit(left, right, SemanticEquality::Exact, 0)
                .unwrap_err(),
            PersistentMapRejection::InvalidFragmentProjection
        );
    }
}

#[test]
fn shared_semantic_kernel_budget_is_typed_lexical_and_reentrant() {
    let source = IndependentSemanticSource::dag_tuple(true);
    for error in [
        semantic_kernel::semantic_equal_with_limit(&source, &source, SemanticEquality::Exact, 0)
            .unwrap_err(),
        exact_semantic_hash_with_limit(&FixedMapKeyState, &source, 0).unwrap_err(),
    ] {
        let PersistentMapRejection::SemanticWorkspaceLimit { limit: Some(limit) } = error else {
            panic!("tiny semantic scratch cap must return its typed limit")
        };
        assert!(limit.required_known_payload_bytes > 0);
        assert_eq!(limit.configured_known_payload_bytes, 0);
    }

    let outer = PreparedSemanticOperation::with_limit((), 4 * 1024);
    let mut outer_scratch = outer.budget.scratch();
    let mut outer_tasks: Vec<OtpHashTask<usize>> = Vec::new();
    outer_scratch
        .reserve_vec(&mut outer_tasks, 1, true, "outer hash task")
        .unwrap();

    let inner = PreparedSemanticOperation::with_limit((), 4 * 1024);
    let mut inner_scratch = inner.budget.scratch();
    let mut inner_tasks: Vec<OtpHashTask<usize>> = Vec::new();
    inner_scratch
        .reserve_vec(&mut inner_tasks, 1, true, "inner hash task")
        .unwrap();
    drop(inner_scratch);
    assert_eq!(inner.budget.live_known_payload_bytes.get(), 0);
    assert!(inner.budget.peak_known_payload_bytes.get() > 0);

    drop(outer_scratch);
    assert_eq!(outer.budget.live_known_payload_bytes.get(), 0);
    assert!(outer.budget.peak_known_payload_bytes.get() > 0);

    struct DropProbe(Arc<AtomicUsize>);

    impl Drop for DropProbe {
        fn drop(&mut self) {
            self.0.fetch_add(1, AtomicOrdering::SeqCst);
        }
    }

    let drops = Arc::new(AtomicUsize::new(0));
    drop(PreparedSemanticOperation::with_limit(
        DropProbe(Arc::clone(&drops)),
        0,
    ));
    assert_eq!(drops.load(AtomicOrdering::SeqCst), 1);

    assert!(
        semantic_equal_with(&source, &source, SemanticEquality::Exact)
            .unwrap()
            .0
    );
    exact_semantic_hash(&FixedMapKeyState, &source).unwrap();
}

#[test]
fn store_semantic_operation_budget_covers_preparation_planners_and_retry() {
    fn assert_limit(error: PersistentMapRejection, configured: usize) {
        let PersistentMapRejection::SemanticWorkspaceLimit { limit: Some(limit) } = error else {
            panic!("Store semantic operation must return its typed workspace limit")
        };
        assert!(limit.required_known_payload_bytes > configured);
        assert_eq!(limit.configured_known_payload_bytes, configured);
    }

    let domains = TestDomains::new();
    let pairs = (0_i64..64)
        .map(|value| (value, value * 3))
        .collect::<Vec<_>>();
    let (left_fragment, left_probe) = domains.hamt_map_of_small_pairs(&pairs);
    let (right_fragment, right_probe) = domains.hamt_map_of_small_pairs(&pairs);
    let mut workspace = PersistentSemanticWorkspace::default();

    assert_limit(
        workspace
            .hash_root_with_operation_limit(&FixedMapKeyState, &left_fragment, 1024)
            .unwrap_err(),
        1024,
    );
    let left_hash = workspace
        .hash_root_with_operation_limit(
            &FixedMapKeyState,
            &left_fragment,
            MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES,
        )
        .unwrap();
    let right_hash = workspace
        .hash_root_with_operation_limit(
            &FixedMapKeyState,
            &right_fragment,
            MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES,
        )
        .unwrap();
    assert_eq!(left_hash, right_hash);
    assert_limit(
        workspace
            .exact_equal_with_operation_limit(&left_fragment, &right_fragment, 1024)
            .unwrap_err(),
        1024,
    );
    assert!(
        workspace
            .exact_equal_with_operation_limit(
                &left_fragment,
                &right_fragment,
                MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES,
            )
            .unwrap()
    );

    let outer = PreparedSemanticOperation::with_limit((), 4096);
    let mut outer_scratch = outer.budget.scratch();
    let mut outer_tasks: Vec<OtpHashTask<usize>> = Vec::new();
    outer_scratch
        .reserve_vec(&mut outer_tasks, 1, true, "outer hash task")
        .unwrap();
    let outer_live = outer.budget.live_known_payload_bytes.get();
    workspace
        .hash_root_with_operation_limit(
            &FixedMapKeyState,
            &left_fragment,
            MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES,
        )
        .unwrap();
    assert_eq!(outer.budget.live_known_payload_bytes.get(), outer_live);
    drop(outer_scratch);
    assert_eq!(outer.budget.live_known_payload_bytes.get(), 0);

    let left_nested = PersistentMapStore::new_hamt_dynamic(domains.vm.clone())
        .into_nested_root(&domains.vm)
        .unwrap();
    let right_nested = PersistentMapStore::new_hamt_dynamic(domains.vm.clone())
        .into_nested_root(&domains.vm)
        .unwrap();
    assert_limit(
        workspace
            .hash_root_with_operation_limit(&FixedMapKeyState, &left_nested, 0)
            .unwrap_err(),
        0,
    );
    assert!(
        workspace
            .exact_equal_with_operation_limit(
                &left_nested,
                &right_nested,
                MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES,
            )
            .unwrap()
    );

    assert!(left_probe.upgrade().is_some());
    assert!(right_probe.upgrade().is_some());
    drop((left_fragment, right_fragment));
    assert!(left_probe.upgrade().is_none());
    assert!(right_probe.upgrade().is_none());
}

#[test]
fn persistent_binding_forest_routes_raw_maps_without_replacing_original_heads() {
    let domains = TestDomains::new();
    for shape in [FragmentObjectShape::FlatMap, FragmentObjectShape::HamtMap] {
        let pairs = (0..40).map(|key| (key, key + 100)).collect::<Vec<_>>();
        let (root, probe) = domains.structural_map_of_small_pairs(shape, &pairs);
        let original = root.clone();
        let locus = root.resolve_fragment().unwrap().unwrap();
        let forest =
            PersistentSemanticForest::from_persistent_binding_roots(small(1), root).unwrap();
        assert!(forest.roots[1].same_storage(&original));
        let store = forest
            .borrowed_fragment_map_store(&original, locus)
            .unwrap();
        if shape == FragmentObjectShape::FlatMap {
            assert_eq!(store.unwrap().len(), 40);
            assert!(matches!(
                forest.root_value_at(1).unwrap(),
                SemanticValue::Object(PreparedSemanticObject::Map(SemanticMapLocation::Store(_)))
            ));
            assert_eq!(forest.fragment_map_store_overrides.len(), 1);
            assert_eq!(forest.nested_stores.len(), 1);
        } else {
            assert!(store.is_none());
            assert!(matches!(
                forest.root_value_at(1).unwrap(),
                SemanticValue::Object(PreparedSemanticObject::Map(
                    SemanticMapLocation::Fragment { .. }
                ))
            ));
            for (index, &(key, value)) in pairs.iter().enumerate() {
                let (actual_key, actual_value) = forest
                    .plan
                    .borrowed_fragment_map_pair(&original, locus, index)
                    .unwrap();
                assert!(
                    matches!(actual_key.decode().unwrap(), DecodedFragmentStorageWord::Small(actual) if actual == key)
                );
                assert!(
                    matches!(actual_value.decode().unwrap(), DecodedFragmentStorageWord::Small(actual) if actual == value)
                );
            }
            assert!(forest.fragment_map_store_overrides.is_empty());
            assert!(forest.nested_stores.is_empty());
        }
        assert!(persistent_literal_area_words(&forest).unwrap().is_some());
        drop(original);
        assert!(probe.upgrade().is_some());
        drop(forest);
        assert!(probe.upgrade().is_none());
    }
}

#[test]
fn module_literal_area_size_counts_all_roots_and_deduplicates_shared_objects() {
    let domains = TestDomains::new();
    let (shared, _shared_probe) = domains.tuple_of_smalls(&[7]);
    let shared_forest =
        PersistentSemanticForest::from_module_literal_roots(vec![shared.clone(), shared], &[])
            .unwrap();
    assert_eq!(module_literal_area_words(&shared_forest).unwrap(), Some(2));

    let proof = execution_word_proof();
    let starts = vec![
        proof.fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Tuple),
        proof.fragment_object_start(WordOffset::new(2).unwrap(), FragmentObjectShape::Tuple),
    ];
    let words = vec![
        proof.fragment_header(ObjectKind::Tuple, 1).unwrap(),
        proof.fragment_small(7).unwrap(),
        proof.fragment_header(ObjectKind::Tuple, 1).unwrap(),
        proof.fragment_small(8).unwrap(),
    ];
    let distinct_roots = domains.module_literal_roots_in_one_fragment(
        words,
        starts,
        &[(FragmentRootShape::Boxed, 0), (FragmentRootShape::Boxed, 2)],
    );
    let distinct_forest =
        PersistentSemanticForest::from_module_literal_roots(distinct_roots, &[]).unwrap();
    assert_eq!(
        module_literal_area_words(&distinct_forest).unwrap(),
        Some(4)
    );
}

#[test]
fn literal_area_size_preserves_shared_store_and_fragment_hamt_allocations() {
    let domains = TestDomains::new();
    let (shared_value, _probe) = domains.tuple_of_smalls(&[7]);
    let base = PersistentMapStore::from_hamt_pairs_last_wins(
        domains.vm.clone(),
        std::iter::once((small(0), shared_value))
            .chain((1..64).map(|key| (small(key), small(key * 2))))
            .collect(),
    )
    .unwrap();
    let changed = base
        .scope(&domains.vm)
        .unwrap()
        .put(small(64), small(128))
        .unwrap()
        .store;
    let containers = |store: &PersistentMapStore| {
        store
            .physical_events()
            .filter_map(|event| match event {
                OtpHamtPhysicalEvent::BitmapStart { identity, .. }
                | OtpHamtPhysicalEvent::CollisionStart { identity, .. } => Some(identity),
                _ => None,
            })
            .collect::<HashSet<_>>()
    };
    assert!(
        containers(&base)
            .intersection(&containers(&changed))
            .next()
            .is_some()
    );
    let mut roots = [
        base.into_nested_root(&domains.vm).unwrap(),
        changed.into_nested_root(&domains.vm).unwrap(),
    ];
    let mut previous_size = None;
    // First copy actual Store versions, then their canonical Fragment graph.
    // Both routes must preserve the same private nodes and public value alias.
    for _ in 0..2 {
        let forest = PersistentSemanticForest::from_persistent_binding_roots(
            roots[0].clone(),
            roots[1].clone(),
        )
        .unwrap();
        let estimated = persistent_literal_area_words(&forest).unwrap().unwrap();
        let independent = module_literal_root_words(&forest, 0).unwrap().unwrap()
            + module_literal_root_words(&forest, 1).unwrap().unwrap();
        assert!(
            independent > estimated - 3 + 2,
            "the saving must include shared trie nodes, beyond the two-word tuple"
        );
        let (key, value) = super::super::region_set::copy_persistent_binding_original_roots(
            &domains.fragment_domain,
            &roots[0],
            &roots[1],
            true,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            key.fragment_storage_identity(),
            value.fragment_storage_identity()
        );
        let source = PersistentRootSemanticSource::new(&key).unwrap();
        let backing = source.backing().unwrap();
        let key_locus = key.resolve_fragment().unwrap().unwrap();
        let value_locus = value.resolve_fragment().unwrap().unwrap();
        assert_eq!(key_locus.segment(), value_locus.segment());
        let written = backing
            .segment_published_words(key_locus.segment_offset().0)
            .unwrap();
        let mut pending = vec![key_locus, value_locus];
        let mut visited = HashSet::new();
        let mut physical_words = 0;
        let mut shape_words = 0;
        let mut public_tuples = 0;
        while let Some(object) = pending.pop() {
            if !visited.insert(object) {
                continue;
            }
            let words = backing.detach_object_words(object).unwrap();
            physical_words += words.len() as u64;
            if object.shape() == FragmentObjectShape::HamtMap {
                shape_words += 1;
            } else if object.shape() == FragmentObjectShape::Tuple
                && !backing.is_private_map_allocation(object).unwrap()
            {
                public_tuples += 1;
            }
            let fields = if object.shape() == FragmentObjectShape::HamtMap {
                backing.object_fields(object).unwrap()
            } else {
                words
            };
            for word in fields {
                if let DecodedFragmentStorageWord::Local(reference) = word.decode().unwrap() {
                    pending.push(backing.resolve_reference(reference).unwrap());
                }
            }
        }
        assert_eq!(
            physical_words, written,
            "the actual copy has no unvisited allocations"
        );
        assert_eq!(
            public_tuples, 1,
            "all map values retain the original shared tuple"
        );
        // The writer emits no enclosing pair. Each canonical HAMT container
        // adds one physical shape word beyond its OTP semantic word count.
        assert_eq!(estimated, written - shape_words + 3);
        if let Some(previous) = previous_size {
            assert_eq!(estimated, previous);
        }
        previous_size = Some(estimated);
        roots = [key, value];
    }
}

#[test]
fn literal_area_size_admits_fun_record_and_map_cohorts() {
    let domains = TestDomains::new();
    let proof = execution_word_proof();
    let segment = SegmentId::new(1).unwrap();
    let module = atom_registry::intern_atom(&Atom::known("literal_area_module"));
    let function = atom_registry::intern_atom(&Atom::known("literal_area_function"));
    let record_name = atom_registry::intern_atom(&Atom::known("literal_area_record"));
    let map_field = atom_registry::intern_atom(&Atom::known("map"));
    let mut words = Vec::new();
    let mut starts = Vec::new();

    let map_offset = words.len();
    let key_tuple_offset = map_offset + 5;
    starts.push(proof.fragment_object_start(
        WordOffset::new(u64::try_from(map_offset).unwrap()).unwrap(),
        FragmentObjectShape::FlatMap,
    ));
    words.extend([
        proof.fragment_header(ObjectKind::FlatMap, 4).unwrap(),
        FragmentStorageWord::from_region_set_scalar(2),
        proof.fragment_local(
            FragmentReferenceKind::Boxed,
            segment,
            WordOffset::new(u64::try_from(key_tuple_offset).unwrap()).unwrap(),
        ),
        proof.fragment_small(10).unwrap(),
        proof.fragment_small(20).unwrap(),
    ]);
    starts.push(proof.fragment_object_start(
        WordOffset::new(u64::try_from(key_tuple_offset).unwrap()).unwrap(),
        FragmentObjectShape::Tuple,
    ));
    words.extend([
        proof.fragment_header(ObjectKind::Tuple, 2).unwrap(),
        proof.fragment_small(1).unwrap(),
        proof.fragment_small(2).unwrap(),
    ]);

    let fun_offset = words.len();
    starts.push(proof.fragment_object_start(
        WordOffset::new(u64::try_from(fun_offset).unwrap()).unwrap(),
        FragmentObjectShape::Fun,
    ));
    words.extend([
        proof
            .fragment_header(ObjectKind::Fun, FRAGMENT_FUN_METADATA_WORDS as u64)
            .unwrap(),
        proof.fragment_bigint_limb(1),
        proof.fragment_atom(module.index()).unwrap(),
        proof.fragment_atom(function.index()).unwrap(),
        proof.fragment_bigint_limb(1),
        proof.fragment_bigint_limb(u64::from(u32::MAX)),
        proof.fragment_bigint_limb(0),
        proof.fragment_bigint_limb(0),
        proof.fragment_bigint_limb(0),
        proof.fragment_bigint_limb(0),
        proof.fragment_bigint_limb(0),
        proof.fragment_bigint_limb(0),
        proof.fragment_bigint_limb(0),
        proof.fragment_bigint_limb(0),
        proof.fragment_bigint_limb(0),
    ]);

    let record_offset = proof.append_native_record_fixture(
        segment,
        &mut words,
        &mut starts,
        module.index(),
        record_name.index(),
        true,
        &[(map_field.index(), proof.fragment_small(3).unwrap())],
    );

    let module_roots = domains.module_literal_roots_in_one_fragment(
        words,
        starts,
        &[
            (FragmentRootShape::Boxed, map_offset),
            (FragmentRootShape::Boxed, fun_offset),
            (FragmentRootShape::Boxed, record_offset),
        ],
    );
    for root in [module_roots[1].clone(), module_roots[2].clone()] {
        let persistent_forest =
            PersistentSemanticForest::from_persistent_binding_roots(small(7), root).unwrap();
        assert!(
            persistent_literal_area_words(&persistent_forest)
                .unwrap()
                .is_none()
        );
    }
    let module_forest =
        PersistentSemanticForest::from_module_literal_roots(module_roots, &[]).unwrap();
    assert!(module_literal_area_words(&module_forest).unwrap().is_some());

    let (map, _map_probe) =
        domains.compound_with_flat_map(FragmentObjectShape::Tuple, &[(1, 10), (2, 20)]);
    let persistent_forest =
        PersistentSemanticForest::from_persistent_binding_roots(small(7), map).unwrap();
    assert!(
        persistent_literal_area_words(&persistent_forest)
            .unwrap()
            .is_some()
    );
}

#[test]
fn persistent_binding_raw_store_children_keep_the_original_fragment_loci() {
    let domains = TestDomains::new();
    let (root, probe) = domains.nested_structural_map_chain(FragmentObjectShape::HamtMap, 3);
    let original = root.clone();
    let forest = PersistentSemanticForest::from_persistent_binding_roots(small(1), root).unwrap();
    assert!(forest.fragment_map_store_overrides.is_empty());
    let backing = forest.fragment_edges[0].semantic_backing().unwrap();
    let mut locus = original.resolve_fragment().unwrap().unwrap();
    for index in 0..3 {
        let (_, original_value) = backing
            .structural_map_projection(locus)
            .unwrap()
            .pair(0)
            .unwrap();
        let (_, selected_value) = forest
            .plan
            .borrowed_fragment_map_pair(&original, locus, 0)
            .unwrap();
        assert_eq!(selected_value, original_value);
        match original_value.decode().unwrap() {
            DecodedFragmentStorageWord::Local(reference) => {
                assert!(index < 2);
                locus = backing.resolve_reference(reference).unwrap();
            }
            DecodedFragmentStorageWord::Small(value) => {
                assert_eq!((index, value), (2, 91));
            }
            _ => panic!("the original chain contains only a map or its terminal scalar"),
        }
    }
    drop(original);
    drop(forest);
    assert!(probe.upgrade().is_none());
}

#[test]
fn original_copy_selections_distinguish_physical_heads_and_store_roles() {
    let domains = TestDomains::new();
    let store = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(small(1), small(2))],
        )
        .unwrap(),
    );
    let (physical, probe) = domains.opaque_store_map(Arc::clone(&store));
    let nested =
        PersistentRoot::from_nested_store_edge(PersistentNestedStoreEdge::from_shared(store));
    let forest = PersistentSemanticForest::from_persistent_binding_roots(physical, nested).unwrap();
    assert!(matches!(
        forest.literal_root_projection(0).unwrap(),
        PersistentLiteralProjection::Fragment { .. }
    ));
    assert!(matches!(
        forest.literal_root_projection(1).unwrap(),
        PersistentLiteralProjection::Store { .. }
    ));
    let semantic = forest.root_value_at(0).unwrap();
    let SemanticValue::Object(object) = semantic else {
        panic!("physical map has a semantic object")
    };
    match forest.literal_object_field_projection(object, 0).unwrap() {
        PersistentLiteralProjection::Inline(value) => assert_eq!(value.as_small(), Some(1)),
        _ => panic!("the original Store Entry key remains its inline selection"),
    }
    drop(forest);
    assert!(probe.upgrade().is_none());
}

#[test]
fn persistent_semantic_forest_reuses_one_preparation_and_kernel_budget() {
    let domains = TestDomains::new();
    let resource_drops = Arc::new(AtomicUsize::new(0));
    let (fragment_key, fragment_probe) =
        domains.resource(counted_resource(Arc::clone(&resource_drops)));
    let nested = PersistentMapStore::from_hamt_pairs_last_wins(
        domains.vm.clone(),
        vec![(small(3), small(30))],
    )
    .unwrap()
    .into_nested_root(&domains.vm)
    .unwrap();
    let store = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(fragment_key, nested)],
        )
        .unwrap(),
    );
    let operation = PreparedSemanticOperation::try_prepare(|budget| {
        PersistentSemanticForest::from_stores(vec![Arc::clone(&store), Arc::clone(&store)], budget)
    })
    .unwrap();
    let prepared_live = operation.budget.live_known_payload_bytes.get();
    assert!(prepared_live > 0);
    assert_eq!(
        prepared_live,
        operation.prepared.retained_known_payload_bytes()
    );
    let store_probe = Arc::downgrade(&store);

    let first = operation.prepared.root(0).unwrap();
    let second = operation.prepared.root(1).unwrap();
    let first_hash = exact_semantic_hash_using_budget(&FixedMapKeyState, &first, &operation.budget)
        .unwrap()
        .0;
    let second_hash =
        exact_semantic_hash_using_budget(&FixedMapKeyState, &second, &operation.budget)
            .unwrap()
            .0;
    assert_eq!(first_hash, second_hash);
    assert!(
        semantic_kernel::semantic_equal_using_budget(
            &first,
            &second,
            SemanticEquality::Exact,
            &operation.budget,
        )
        .unwrap()
        .0
    );
    assert_eq!(
        operation.budget.live_known_payload_bytes.get(),
        prepared_live
    );
    assert!(operation.budget.peak_known_payload_bytes.get() >= prepared_live);
    assert!(fragment_probe.upgrade().is_some());
    assert_eq!(resource_drops.load(AtomicOrdering::Relaxed), 0);
    drop(operation);
    drop(store);
    assert!(store_probe.upgrade().is_none());
    assert!(fragment_probe.upgrade().is_none());
    assert_eq!(resource_drops.load(AtomicOrdering::Relaxed), 1);
}

#[test]
fn semantic_forest_allocation_faults_are_retryable() {
    let domains = TestDomains::new();
    let (fragment_key, fragment_probe) = domains.tuple_of_smalls(&[1, 2, 3]);
    let nested = PersistentMapStore::from_hamt_pairs_last_wins(
        domains.vm.clone(),
        vec![(small(4), small(40))],
    )
    .unwrap()
    .into_nested_root(&domains.vm)
    .unwrap();
    let store = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(fragment_key, nested)],
        )
        .unwrap(),
    );
    let store_strong = Arc::strong_count(&store);

    arm_semantic_reserve_fault(usize::MAX);
    let baseline = PreparedSemanticOperation::try_prepare(|budget| {
        PersistentSemanticForest::from_stores(vec![Arc::clone(&store)], budget)
    })
    .unwrap();
    let (armed, attempts) = clear_semantic_reserve_fault();
    assert!(armed);
    assert!(attempts > 0);
    drop(baseline);
    assert_eq!(Arc::strong_count(&store), store_strong);

    let mut saw_plan_arc = false;
    for ordinal in 0..attempts {
        arm_semantic_reserve_fault(ordinal);
        let failure = PreparedSemanticOperation::try_prepare(|budget| {
            PersistentSemanticForest::from_stores(vec![Arc::clone(&store)], budget)
        })
        .err()
        .expect("each observed semantic reserve ordinal must reject");
        let PersistentMapRejection::Storage { stage } = failure else {
            panic!("semantic plan fault must be classified as storage")
        };
        saw_plan_arc |= stage == "semantic-plan Arc payload";
        assert!(!clear_semantic_reserve_fault().0);
        assert_eq!(Arc::strong_count(&store), store_strong);
        assert!(fragment_probe.upgrade().is_some());
    }
    assert!(saw_plan_arc);

    let retry = PreparedSemanticOperation::try_prepare(|budget| {
        PersistentSemanticForest::from_stores(vec![Arc::clone(&store)], budget)
    })
    .unwrap();
    drop((retry, store));
    assert!(fragment_probe.upgrade().is_none());
}

#[test]
fn semantic_plan_reachability_reserves_repeated_shared_dependencies() {
    let domains = TestDomains::new();
    let nested = PersistentMapStore::from_hamt_pairs_last_wins(
        domains.vm.clone(),
        vec![(small(0), small(1))],
    )
    .unwrap()
    .into_nested_root(&domains.vm)
    .unwrap();
    let store = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            (0_i64..64)
                .map(|key| (small(key), nested.clone()))
                .collect(),
        )
        .unwrap(),
    );
    let source_strong = Arc::strong_count(&store);

    arm_semantic_reserve_fault(usize::MAX);
    let baseline = PersistentSemanticForest::from_stores(
        vec![Arc::clone(&store)],
        &SemanticWorkspaceBudget::new(usize::MAX),
    )
    .unwrap();
    assert_eq!(baseline.nested_stores.len(), 2);
    let (armed, attempts) = clear_semantic_reserve_fault();
    assert!(armed);
    assert!(attempts > 0);
    drop(baseline);
    assert_eq!(Arc::strong_count(&store), source_strong);

    let mut saw_reachability_stack = false;
    for ordinal in 0..attempts {
        arm_semantic_reserve_fault(ordinal);
        let failure = PersistentSemanticForest::from_stores(
            vec![Arc::clone(&store)],
            &SemanticWorkspaceBudget::new(usize::MAX),
        )
        .err()
        .expect("each observed semantic reserve ordinal must reject");
        let PersistentMapRejection::Storage { stage } = failure else {
            panic!("semantic reachability fault must be classified as storage")
        };
        saw_reachability_stack |= stage == "persistent semantic plan Store reachability stack";
        assert!(!clear_semantic_reserve_fault().0);
        assert_eq!(Arc::strong_count(&store), source_strong);
    }
    assert!(saw_reachability_stack);

    let retry = PersistentSemanticForest::from_stores(
        vec![Arc::clone(&store)],
        &SemanticWorkspaceBudget::new(usize::MAX),
    )
    .unwrap();
    assert_eq!(retry.nested_stores.len(), 2);
}

#[test]
fn live_semantic_store_root_box_overcapacity_fault_is_typed_and_retryable() {
    fn overcapacity_roots(
        budget: &SemanticWorkspaceBudget,
    ) -> Result<Vec<PersistentRoot>, PersistentMapRejection> {
        let mut roots = Vec::new();
        budget.reserve_vec(&mut roots, 4, true, "live semantic Store roots builder")?;
        roots.push(small(1));
        Ok(roots)
    }

    arm_semantic_reserve_fault(1);
    let failure = PreparedSemanticOperation::try_prepare(|budget| {
        finish_semantic_exact_box(
            overcapacity_roots(budget)?,
            "live semantic Store roots box",
            Some(budget),
        )
    })
    .err()
    .expect("the armed exact root box reserve must reject");
    assert_eq!(
        failure,
        PersistentMapRejection::storage("live semantic Store roots box")
    );
    assert!(!clear_semantic_reserve_fault().0);

    let retry = PreparedSemanticOperation::try_prepare(|budget| {
        finish_semantic_exact_box(
            overcapacity_roots(budget)?,
            "live semantic Store roots box",
            Some(budget),
        )
    })
    .unwrap();
    assert_eq!(retry.prepared.len(), 1);
}

/// Pinned OTP 29.0.5 uses raw float bits for exact equality and its private
/// HAMT hash. `erts_internal:cmp_term/2` orders `-0.0` before `+0.0`, and
/// a map retains both keys. Every integer sorts before every float in that
/// exact order, while a numerically equal integer and float remain separate
/// map keys. Independently rebuilt bignums collapse to one key.
/// OTP 29.0.5 strips high zero magnitude bytes before constructing a
/// bignum and rejects nonfinite `NEW_FLOAT_EXT` values. The semantic source
/// contract fails the analogous invalid projections before either shared
/// equality or routing can observe them.

#[test]
fn fragment_numeric_admission_matches_pinned_otp_29_0_5_map_vector() {
    let domains = TestDomains::new();
    let routing = FixedMapKeyState;
    for value in [
        NumBigInt::from(1_u8) << 100_u32,
        -((NumBigInt::from(1_u8) << 100_u32) + NumBigInt::from(1_u8)),
    ] {
        let independent = IndependentSemanticSource {
            nodes: vec![IndependentNode::BigInt(value.clone())],
            root: 0,
        };
        let rebuilt = IndependentSemanticSource {
            nodes: vec![IndependentNode::BigInt(
                value.to_string().parse().expect("canonical decimal bignum"),
            )],
            root: 0,
        };
        let (fragment, _) = domains.boxed_bigint(&value);
        let fragment_source = PersistentRootSemanticSource::new(&fragment).unwrap();
        assert!(
            exact_semantic_equal(&fragment_source, &independent)
                .unwrap()
                .0
        );
        assert!(exact_semantic_equal(&independent, &rebuilt).unwrap().0);
        assert_eq!(
            exact_semantic_hash(&routing, &fragment_source).unwrap().0,
            exact_semantic_hash(&routing, &independent).unwrap().0
        );
        assert_eq!(
            exact_semantic_hash(&routing, &independent).unwrap().0,
            exact_semantic_hash(&routing, &rebuilt).unwrap().0
        );
    }

    for value in [-0.0, 0.0, f64::MIN_POSITIVE, -19.5] {
        let independent = IndependentSemanticSource {
            nodes: vec![IndependentNode::Float(value)],
            root: 0,
        };
        let (fragment, _) = domains.boxed_float(value);
        let fragment_source = PersistentRootSemanticSource::new(&fragment).unwrap();
        assert!(
            exact_semantic_equal(&fragment_source, &independent)
                .unwrap()
                .0
        );
        assert_eq!(
            exact_semantic_hash(&routing, &fragment_source).unwrap().0,
            exact_semantic_hash(&routing, &independent).unwrap().0
        );
    }

    let negative_zero = IndependentSemanticSource {
        nodes: vec![IndependentNode::Float(-0.0)],
        root: 0,
    };
    let positive_zero = IndependentSemanticSource {
        nodes: vec![IndependentNode::Float(0.0)],
        root: 0,
    };
    assert!(
        !exact_semantic_equal(&negative_zero, &positive_zero)
            .unwrap()
            .0
    );
    assert_ne!(
        exact_semantic_hash(&routing, &negative_zero).unwrap().0,
        exact_semantic_hash(&routing, &positive_zero).unwrap().0
    );

    let integer = IndependentSemanticSource {
        nodes: vec![IndependentNode::Small(1)],
        root: 0,
    };
    let float = IndependentSemanticSource {
        nodes: vec![IndependentNode::Float(1.0)],
        root: 0,
    };
    assert!(!exact_semantic_equal(&integer, &float).unwrap().0);
    assert!(
        semantic_equal_with(&integer, &float, SemanticEquality::Equivalent)
            .unwrap()
            .0
    );
    let beyond_lossless = IndependentSemanticSource {
        nodes: vec![IndependentNode::BigInt(
            (NumBigInt::from(1_u8) << 61_u32) + NumBigInt::from(1_u8),
        )],
        root: 0,
    };
    let rounded_float = IndependentSemanticSource {
        nodes: vec![IndependentNode::Float((1_u64 << 61) as f64)],
        root: 0,
    };
    assert!(
        !semantic_equal_with(
            &beyond_lossless,
            &rounded_float,
            SemanticEquality::Equivalent,
        )
        .unwrap()
        .0
    );
    assert!(
        semantic_equal_with(&negative_zero, &positive_zero, SemanticEquality::Equivalent,)
            .unwrap()
            .0
    );

    let big = NumBigInt::from(1_u8) << 100_u32;
    let rebuilt_big: NumBigInt = big.to_string().parse().expect("canonical decimal bignum");
    let store = PersistentMapStore::from_hamt_pairs_last_wins(
        domains.vm.clone(),
        vec![
            (domains.boxed_float(-0.0).0, small(10)),
            (domains.boxed_float(0.0).0, small(20)),
            (small(1), small(30)),
            (domains.boxed_float(1.0).0, small(40)),
            (domains.boxed_bigint(&big).0, small(50)),
            (domains.boxed_bigint(&rebuilt_big).0, small(60)),
        ],
    )
    .unwrap();
    assert_eq!(store.len(), 5);
    for (query, expected) in [
        (domains.boxed_float(-0.0).0, 10),
        (domains.boxed_float(0.0).0, 20),
        (small(1), 30),
        (domains.boxed_float(1.0).0, 40),
        (domains.boxed_bigint(&rebuilt_big).0, 60),
    ] {
        let found = store
            .scope(&domains.vm)
            .unwrap()
            .get(&query)
            .unwrap()
            .0
            .unwrap();
        assert_small(found.value(), expected);
    }
}

#[test]
fn nested_fragment_numerics_ignore_source_topology() {
    let domains = TestDomains::new();
    let integer = -((NumBigInt::from(1_u8) << 130_u32) + NumBigInt::from(17_u8));
    let (shared, _) = domains.numeric_dag_tuple(&integer, -0.0, true);
    let (duplicated, _) = domains.numeric_dag_tuple(&integer, -0.0, false);
    let routing = FixedMapKeyState;
    assert!(semantic_equal(&shared, &duplicated).unwrap().0);
    assert_eq!(
        semantic_hash(&routing, &shared).unwrap().0,
        semantic_hash(&routing, &duplicated).unwrap().0
    );

    let store = PersistentMapStore::new_hamt_dynamic(domains.vm.clone())
        .scope(&domains.vm)
        .unwrap()
        .put(shared, small(9))
        .unwrap()
        .store;
    let found = store
        .scope(&domains.vm)
        .unwrap()
        .get(&duplicated)
        .unwrap()
        .0
        .unwrap();
    assert_small(found.value(), 9);
}

/// OTP 29.0.5 strips high zero magnitude bytes before constructing a
/// bignum and rejects nonfinite `NEW_FLOAT_EXT` values. The semantic source
/// contract fails the analogous invalid projections before either shared
/// equality or routing can observe them.

#[test]
fn boxed_numeric_semantic_boundary_rejects_malformed_sources() {
    let requires_box = crate::fixnum::FIXNUM_MAX + 1;
    let malformed_small = IndependentSemanticSource {
        nodes: vec![IndependentNode::Small(requires_box)],
        root: 0,
    };
    assert_eq!(
        exact_semantic_hash(&FixedMapKeyState, &malformed_small)
            .err()
            .unwrap(),
        PersistentMapRejection::NonCanonicalSmallInteger
    );
    let canonical_bigint = IndependentSemanticSource {
        nodes: vec![IndependentNode::BigInt(NumBigInt::from(requires_box))],
        root: 0,
    };
    assert_eq!(
        exact_semantic_equal(&malformed_small, &canonical_bigint)
            .err()
            .unwrap(),
        PersistentMapRejection::NonCanonicalSmallInteger
    );

    let malformed_bigint = IndependentSemanticSource {
        nodes: vec![IndependentNode::BigInt(NumBigInt::from(7_i64))],
        root: 0,
    };
    assert_eq!(
        exact_semantic_hash(&FixedMapKeyState, &malformed_bigint)
            .err()
            .unwrap(),
        PersistentMapRejection::NonCanonicalBoxedInteger
    );
    let canonical_small = IndependentSemanticSource {
        nodes: vec![IndependentNode::Small(7)],
        root: 0,
    };
    assert_eq!(
        exact_semantic_equal(&canonical_small, &malformed_bigint)
            .err()
            .unwrap(),
        PersistentMapRejection::NonCanonicalBoxedInteger
    );

    for value in [f64::INFINITY, f64::NEG_INFINITY, f64::NAN] {
        let independent = IndependentSemanticSource {
            nodes: vec![IndependentNode::Float(value)],
            root: 0,
        };
        assert_eq!(
            exact_semantic_hash(&FixedMapKeyState, &independent)
                .err()
                .unwrap(),
            PersistentMapRejection::NonFiniteFloat
        );
    }
}

#[test]
fn canonical_atom_names_bridge_inline_and_fragment_fields() {
    let domains = TestDomains::new();
    let name = Atom::known("persistent_map_atom");
    let (fragment, _) = domains.atom_tuple(&name);
    let (other_fragment, _) = domains.atom_tuple(&name);
    let routing = FixedMapKeyState;
    assert_eq!(
        semantic_hash(&routing, &fragment).unwrap().0,
        semantic_hash(&routing, &other_fragment).unwrap().0
    );
    assert!(semantic_equal(&fragment, &other_fragment).unwrap().0);
    assert_ne!(
        semantic_hash(&routing, &atom("persistent_map_atom"))
            .unwrap()
            .0,
        semantic_hash(&routing, &fragment).unwrap().0,
        "an atom and a one-tuple containing that atom are distinct keys"
    );
}

#[test]
fn unknown_fragment_atom_index_is_typed_and_never_published() {
    const UNUSED_INDEX: u32 = (1 << 24) - 1;
    assert!(atom_registry::resolve(UNUSED_INDEX).is_none());
    let proof = execution_word_proof();
    let segment = SegmentId::new(1).unwrap();
    let words = vec![
        proof.fragment_header(ObjectKind::Tuple, 1).unwrap(),
        proof.fragment_atom(UNUSED_INDEX).unwrap(),
    ];
    let structural = proof.structural_fragment_segment(
        segment,
        WordCount::new(words.len() as u64).unwrap(),
        words,
        vec![proof.fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Tuple)],
    );
    let root = proof.fragment_root_location(
        FragmentRootShape::Boxed,
        segment,
        WordOffset::new(0).unwrap(),
    );
    let mut candidate = proof.fragment_storage_seal_candidate(vec![structural], vec![root]);
    let drop_probe = Arc::new(());
    let probe = Arc::downgrade(&drop_probe);
    candidate.install_drop_probe(drop_probe);
    let error = candidate.seal().unwrap_err();
    let rejection = StructuralFragmentSealRejection::UnknownCanonicalAtom {
        index: UNUSED_INDEX,
    };
    assert_eq!(error.reason(), rejection);
    assert_eq!(error.report().rejection_count(rejection), 1);
    assert_eq!(error.report().seal_successes, 0);
    assert_eq!(error.report().candidates_consumed_by_rejection, 1);
    assert!(probe.upgrade().is_none());
}

#[test]
fn list_semantics_distinguish_proper_improper_and_element_order() {
    let domains = TestDomains::new();
    let (proper, _) = domains.proper_list(&[1, 2]);
    let (same, _) = domains.proper_list(&[1, 2]);
    let (reversed, _) = domains.proper_list(&[2, 1]);
    let (improper, _) = domains.improper_list(1, 2);
    assert!(semantic_equal(&proper, &same).unwrap().0);
    assert!(!semantic_equal(&proper, &reversed).unwrap().0);
    assert!(!semantic_equal(&proper, &improper).unwrap().0);
}

#[test]
fn admitted_map_operations_match_pinned_otp_29_0_5_oracle() {
    // Pinned OTP 29.0.5 oracle. This exact test key/value sequence was
    // passed to `mise exec -- erl -noshell -eval` using maps:from_list/1,
    // maps:get/2, maps:update/3, maps:remove/2, map_size/1, and
    // maps:is_key/2. Its complete result tuple was:
    //
    // {7,11,20,30,41,50,60,71,7,42,6,false,71}
    //
    // OTP implements this boundary in erts/emulator/beam/erl_map.c:
    // maps_from_list_1, erts_maps_put, erts_maps_update, maps_remove_2,
    // and exact EQ key checks in the flat-map and HAMT paths.
    // Exact duplicates are last-wins; {[7], [7]} is unchanged whether
    // its two list fields share one cons object internally; [1,2] and
    // [1|2] remain distinct keys. Point replacement installs the whole
    // incoming pair, while replacing or removing a value does not change
    // unrelated entries.
    let domains = TestDomains::new();
    let (tuple_first, tuple_first_probe) = domains.tuple_of_smalls(&[1, 2]);
    let (tuple_duplicate, tuple_duplicate_probe) = domains.tuple_of_smalls(&[1, 2]);
    let (proper, _) = domains.proper_list(&[1, 2]);
    let (improper, _) = domains.improper_list(1, 2);
    let (dag_shared, dag_shared_probe) = domains.dag_tuple(true);
    let (dag_duplicated, dag_duplicate_probe) = domains.dag_tuple(false);
    let store = PersistentMapStore::from_hamt_pairs_last_wins(
        domains.vm.clone(),
        vec![
            (small(1), small(10)),
            (atom("otp_map_atom"), small(20)),
            (nil(), small(30)),
            (tuple_first, small(40)),
            (proper, small(50)),
            (improper, small(60)),
            (dag_shared, small(70)),
            (small(1), small(11)),
            (tuple_duplicate, small(41)),
            (dag_duplicated, small(71)),
        ],
    )
    .unwrap();
    assert_eq!(store.len(), 7);
    assert!(tuple_first_probe.upgrade().is_none());
    assert!(tuple_duplicate_probe.upgrade().is_some());
    assert!(dag_shared_probe.upgrade().is_none());
    assert!(dag_duplicate_probe.upgrade().is_some());

    for (key, expected) in [(small(1), 11), (atom("otp_map_atom"), 20), (nil(), 30)] {
        let found = store
            .scope(&domains.vm)
            .unwrap()
            .get(&key)
            .unwrap()
            .0
            .unwrap();
        assert_small(found.value(), expected);
    }
    let tuple_query = domains.tuple_of_smalls(&[1, 2]).0;
    assert_small(
        store
            .scope(&domains.vm)
            .unwrap()
            .get(&tuple_query)
            .unwrap()
            .0
            .unwrap()
            .value(),
        41,
    );
    let dag_query = domains.dag_tuple(false).0;
    assert_small(
        store
            .scope(&domains.vm)
            .unwrap()
            .get(&dag_query)
            .unwrap()
            .0
            .unwrap()
            .value(),
        71,
    );

    let updated = store
        .scope(&domains.vm)
        .unwrap()
        .update_existing(tuple_query, small(42))
        .unwrap()
        .store;
    assert!(tuple_first_probe.upgrade().is_none());
    assert!(tuple_duplicate_probe.upgrade().is_some());
    assert_eq!(updated.len(), 7);
    let tuple_remove_query = domains.tuple_of_smalls(&[1, 2]).0;
    let removed = updated
        .scope(&domains.vm)
        .unwrap()
        .remove(&tuple_remove_query)
        .unwrap()
        .store;
    assert_eq!(removed.len(), 6);
    assert!(
        removed
            .scope(&domains.vm)
            .unwrap()
            .get(&tuple_remove_query)
            .unwrap()
            .0
            .is_none()
    );
    assert!(
        removed
            .scope(&domains.vm)
            .unwrap()
            .get(&dag_query)
            .unwrap()
            .0
            .is_some()
    );
}

#[test]
fn foreign_vm_shared_and_aliased_cohorts_are_rejected_before_publication() {
    let domains = TestDomains::new();
    let foreign = TestDomains::new();
    let empty = PersistentMapStore::new_hamt_dynamic(domains.vm.clone());
    let (foreign_key, _) = foreign.tuple_of_smalls(&[1]);
    assert_eq!(
        empty
            .scope(&domains.vm)
            .unwrap()
            .put(foreign_key, small(1))
            .err()
            .unwrap(),
        PersistentMapRejection::ForeignRoot
    );
    assert_eq!(
        empty.scope(&foreign.vm).err().unwrap(),
        PersistentMapRejection::ForeignStoreScope
    );

    let (shared_key, _) = domains.tuple_of_smalls(&[2]);
    let retained = shared_key.clone();
    assert_eq!(
        empty
            .scope(&domains.vm)
            .unwrap()
            .put(shared_key, small(1))
            .err()
            .unwrap()
            .cause(),
        &PersistentMapRejection::SharedFragmentCohort { strong_count: 2 }
    );
    drop(retained);

    let (key, _) = domains.tuple_of_smalls(&[3]);
    let value = key.clone();
    assert_eq!(
        empty
            .scope(&domains.vm)
            .unwrap()
            .put(key, value)
            .err()
            .unwrap(),
        PersistentMapRejection::AliasedIndependentCohorts
    );
    assert!(empty.is_empty());
}

#[test]
fn cyclic_fragment_is_rejected_before_publication_and_defensive_scan_is_bounded() {
    let proof = execution_word_proof();
    let segment = SegmentId::new(1).unwrap();
    let words = vec![
        proof.fragment_header(ObjectKind::Tuple, 1).unwrap(),
        proof.fragment_local(
            FragmentReferenceKind::Boxed,
            segment,
            WordOffset::new(0).unwrap(),
        ),
    ];
    let structural = proof.structural_fragment_segment(
        segment,
        WordCount::new(2).unwrap(),
        words,
        vec![proof.fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Tuple)],
    );
    let root = proof.fragment_root_location(
        FragmentRootShape::Boxed,
        segment,
        WordOffset::new(0).unwrap(),
    );
    let mut candidate = proof.fragment_storage_seal_candidate(vec![structural], vec![root]);
    let candidate_probe = Arc::new(());
    let candidate_weak = Arc::downgrade(&candidate_probe);
    candidate.install_drop_probe(candidate_probe);
    let error = candidate.seal().err().unwrap();
    assert_eq!(error.reason(), StructuralFragmentSealRejection::Cycle);
    assert!(candidate_weak.upgrade().is_none());

    // The accepted structural seal makes this branch unreachable through
    // PersistentRoot. A test-only typed projection nevertheless proves the
    // shared kernel fails a self edge iteratively if that invariant is
    // violated, without publishing a store or leaking its backing.
    let backing_probe = Arc::new(());
    let backing_weak = Arc::downgrade(&backing_probe);
    let (backing, resolved) = cyclic_tuple_fragment_test_projection(backing_probe);
    {
        let source = PersistentRootSemanticSource::fragment_projection(&backing, resolved);
        assert_eq!(
            exact_semantic_hash(&FixedMapKeyState, &source)
                .err()
                .unwrap(),
            PersistentMapRejection::CyclicFragmentGraph
        );
    }
    drop(backing);
    assert!(backing_weak.upgrade().is_none());
}

#[test]
fn semantic_comparison_distinguishes_candidates_exactly() {
    assert!(!semantic_equal(&small(1), &small(2)).unwrap().0);
    assert!(semantic_equal(&small(2), &small(2)).unwrap().0);
}

#[test]
fn semantic_equality_accepts_valid_lists_beyond_the_audit_work_cap() {
    let domains = TestDomains::new();
    let values = vec![1; 500_001];
    let (list, _) = domains.proper_list(&values);
    let (other_list, _) = domains.proper_list(&values);
    for right in [&list, &other_list] {
        let (equal, work) = semantic_equal(&list, right).unwrap();
        assert!(equal);
        assert_eq!(work.equality_stack_peak_len, 1);
        assert_eq!(work.equality_seen_peak_len, 0);
    }
    let mut different_values = values;
    *different_values.last_mut().unwrap() = 2;
    let (different, _) = domains.proper_list(&different_values);
    assert!(!semantic_equal(&list, &different).unwrap().0);
    let (shorter, _) = domains.proper_list(&different_values[..different_values.len() - 1]);
    assert!(!semantic_equal(&list, &shorter).unwrap().0);
    assert!(!semantic_equal(&shorter, &list).unwrap().0);
}

#[test]
fn semantic_binary_copy_preserves_normalized_windows_and_partial_padding() {
    let data = [0xd6, 0xa9, 0x5a, 0xe3, 0x10, 0xc7, 0x8b, 0x5d, 0xa0];
    for (bit_start, bit_len, expected) in [
        (0, 0, vec![]),
        (0, 13, vec![0xd6, 0xa8]),
        (0, 64, vec![0xd6, 0xa9, 0x5a, 0xe3, 0x10, 0xc7, 0x8b, 0x5d]),
        (0, 67, data.to_vec()),
        (1, 64, vec![0xad, 0x52, 0xb5, 0xc6, 0x21, 0x8f, 0x16, 0xbb]),
        (7, 60, vec![0x54, 0xad, 0x71, 0x88, 0x63, 0xc5, 0xae, 0xd0]),
        (8, 64, data[1..].to_vec()),
    ] {
        let source = SemanticBinary::Borrowed {
            data: &data,
            bit_start,
            bit_len,
        };
        assert_eq!(copy_semantic_binary(source).unwrap(), (expected, bit_len));
    }
}

#[test]
fn lexical_iodata_root_binary_reuses_normalized_part_and_keeps_list_append() {
    let source = IndependentSemanticSource {
        nodes: vec![
            IndependentNode::Binary {
                data: vec![0xd6, 0xa9, 0],
                bit_start: 1,
                bit_len: 16,
            },
            IndependentNode::Small(0x5a),
            IndependentNode::Nil,
            IndependentNode::Cons([1, 2]),
            IndependentNode::Cons([0, 3]),
        ],
        root: 0,
    };
    let expected = Some(vec![0xad, 0x52]);
    assert_eq!(
        lexical_project_iodata(&source, source.root_value().unwrap()).unwrap(),
        expected
    );
    assert_eq!(
        lexical_project_iodata(&source, source.value(4).unwrap()).unwrap(),
        Some(vec![0xad, 0x52, 0x5a])
    );
}

#[test]
fn semantic_scratch_reports_deep_and_dag_capacity_without_rss_claims() {
    let domains = TestDomains::new();
    let values: Vec<i64> = (0..2_048).collect();
    let (deep_left, _) = domains.proper_list(&values);
    let (deep_right, _) = domains.proper_list(&values);
    let routing = FixedMapKeyState;
    let (_, hash_work) = semantic_hash(&routing, &deep_left).unwrap();
    assert_eq!(hash_work.object_visits, 2_048);
    assert!(hash_work.task_peak_len > 0);
    assert!(
        hash_work.task_peak_len < 2_048,
        "cons tails stream through a bounded task stack"
    );
    assert!(hash_work.memo_peak_len >= 2_048);
    assert!(hash_work.task_capacity >= hash_work.task_peak_len);
    assert!(hash_work.memo_capacity >= hash_work.memo_peak_len);
    assert!(hash_work.scratch_peak_known_payload_bytes > 0);
    assert!(hash_work.hash_table_bucket_layout_unavailable);
    assert!(hash_work.allocator_header_bytes_unavailable);

    let (equal, equality_work) = semantic_equal(&deep_left, &deep_right).unwrap();
    assert!(equal);
    // Scalar-headed cons tails use one pending pair without DAG memo rows.
    assert_eq!(equality_work.equality_stack_peak_len, 1);
    assert_eq!(equality_work.equality_seen_peak_len, 0);
    assert!(equality_work.equality_seen_capacity >= equality_work.equality_seen_peak_len);
    assert!(equality_work.scratch_peak_known_payload_bytes > 0);

    let (dag, _) = domains.dag_tuple(true);
    let (_, dag_work) = semantic_hash(&routing, &dag).unwrap();
    assert_eq!(dag_work.object_visits, 2);
    assert_eq!(dag_work.field_visits, 4);
    assert!(dag_work.memo_peak_len >= 2);
    let (other_dag, _) = domains.dag_tuple(true);
    let (equal, equality_work) = semantic_equal(&dag, &other_dag).unwrap();
    assert!(equal);
    // The tuple uses a memo row; its shared scalar-headed cons streams.
    assert_eq!(equality_work.equality_seen_peak_len, 1);
    assert!(equality_work.equality_seen_capacity >= equality_work.equality_seen_peak_len);
    assert!(equality_work.scratch_peak_known_payload_bytes > 0);
}

#[test]
fn ordered_materialization_empty_single_repeated_and_version_lifetimes_are_exact() {
    let domains = TestDomains::new();
    let empty = PersistentMapStore::new_hamt_dynamic(domains.vm.clone());
    let (empty_rows, empty_report) = empty
        .scope(&domains.vm)
        .unwrap()
        .materialize_beam_key_order()
        .unwrap();
    assert!(empty_rows.is_empty());
    assert_eq!(empty_report.len, 0);
    assert_eq!(empty_report.row_capacity, 0);
    assert_eq!(empty_report.materialization_inline_bytes, 24);
    assert_eq!(empty_report.retained_known_payload_bytes, 0);
    assert_eq!(empty_report.transient_known_payload_bytes, 0);
    assert_eq!(empty_report.root_clone_operations, 0);
    assert_eq!(empty_report.key_root_clone_operations, 0);
    assert_eq!(empty_report.value_root_clone_operations, 0);

    let (key, key_probe) = domains.tuple_of_smalls(&[1, 2]);
    let (value, value_probe) = domains.proper_list(&[3, 4]);
    let store =
        PersistentMapStore::from_hamt_pairs_last_wins(domains.vm.clone(), vec![(key, value)])
            .unwrap();
    let cursor_store = PersistentMapStore::from_hamt_pairs_last_wins(
        domains.vm.clone(),
        vec![(small(1), small(10)), (small(2), small(20))],
    )
    .unwrap();
    let cursor_before = physical_small_values(&cursor_store);
    let (first, first_report) = store
        .scope(&domains.vm)
        .unwrap()
        .materialize_beam_key_order()
        .unwrap();
    let (second, second_report) = store
        .scope(&domains.vm)
        .unwrap()
        .materialize_beam_key_order()
        .unwrap();
    assert_eq!(first.len(), 1);
    assert_eq!(first_report, second_report);
    assert!(first.rows()[0].0.same_storage(&second.rows()[0].0));
    assert!(first.rows()[0].1.same_storage(&second.rows()[0].1));
    assert_eq!(first.rows()[0].0.fragment_backing_strong_count(), Some(3));
    assert_eq!(first.rows()[0].1.fragment_backing_strong_count(), Some(3));
    let _ = cursor_store
        .scope(&domains.vm)
        .unwrap()
        .materialize_beam_key_order()
        .unwrap();
    assert_eq!(cursor_before, physical_small_values(&cursor_store));
    drop(store);
    assert_eq!(first.rows()[0].0.fragment_backing_strong_count(), Some(2));
    assert_eq!(first.rows()[0].1.fragment_backing_strong_count(), Some(2));
    drop(first);
    assert_eq!(second.rows()[0].0.fragment_backing_strong_count(), Some(1));
    assert_eq!(second.rows()[0].1.fragment_backing_strong_count(), Some(1));
    drop(second);
    assert!(key_probe.upgrade().is_none());
    assert!(value_probe.upgrade().is_none());
}

#[test]
fn ordered_materialization_survives_replacement_removal_and_store_retirement() {
    let domains = TestDomains::new();
    let (stored_key, stored_key_probe) = domains.tuple_of_smalls(&[7, 8]);
    let (stored_value, stored_value_probe) = domains.proper_list(&[9, 10]);
    let first = PersistentMapStore::from_hamt_pairs_last_wins(
        domains.vm.clone(),
        vec![(stored_key, stored_value)],
    )
    .unwrap();
    let (materialization, _) = first
        .scope(&domains.vm)
        .unwrap()
        .materialize_beam_key_order()
        .unwrap();

    let (replacement_key, replacement_key_probe) = domains.tuple_of_smalls(&[7, 8]);
    let (replacement_value, replacement_value_probe) =
        domains.native_record_of_smalls("replacement_module", "replacement", false, &[("v", 11)]);
    let PersistentMapMutation { store: second, .. } = first
        .scope(&domains.vm)
        .unwrap()
        .put(replacement_key, replacement_value)
        .unwrap();
    drop(first);
    assert!(stored_key_probe.upgrade().is_some());
    assert!(stored_value_probe.upgrade().is_some());
    assert!(replacement_key_probe.upgrade().is_some());
    assert!(replacement_value_probe.upgrade().is_some());

    let (removal_key, removal_key_probe) = domains.tuple_of_smalls(&[7, 8]);
    let PersistentMapMutation {
        store: empty_store, ..
    } = second
        .scope(&domains.vm)
        .unwrap()
        .remove(&removal_key)
        .unwrap();
    drop(removal_key);
    assert!(removal_key_probe.upgrade().is_none());
    assert!(empty_store.is_empty());
    drop(second);
    drop(empty_store);
    assert!(replacement_key_probe.upgrade().is_none());
    assert!(replacement_value_probe.upgrade().is_none());
    assert!(stored_key_probe.upgrade().is_some());
    assert!(stored_value_probe.upgrade().is_some());

    assert_eq!(materialization.len(), 1);
    assert_eq!(
        materialization.rows()[0].0.fragment_backing_strong_count(),
        Some(1)
    );
    assert_eq!(
        materialization.rows()[0].1.fragment_backing_strong_count(),
        Some(1)
    );
    drop(materialization);
    assert!(stored_key_probe.upgrade().is_none());
    assert!(stored_value_probe.upgrade().is_none());
}

#[test]
fn ordered_materialization_ignores_insertion_route_and_collision_order() {
    let vm = VmIdentityDomain::new();
    let orders = [
        vec![7, 1, 9, 3, 5, 0, 8, 2, 6, 4],
        vec![0, 1, 2, 3, 4, 5, 6, 7, 8, 9],
        vec![9, 8, 7, 6, 5, 4, 3, 2, 1, 0],
    ];
    let expected_values: Vec<_> = (0..10).map(|key| 90 - key).collect();
    let mut saw_nonsemantic_physical_order = false;
    for order in orders {
        let store = PersistentMapStore::from_hamt_pairs_last_wins(
            vm.clone(),
            order
                .into_iter()
                .map(|key| (small(key), small(90 - key)))
                .collect(),
        )
        .unwrap();
        saw_nonsemantic_physical_order |= physical_small_values(&store) != expected_values;
        let (materialization, report) = store
            .scope(&vm)
            .unwrap()
            .materialize_beam_key_order()
            .unwrap();
        let actual: Vec<_> = materialization
            .rows()
            .iter()
            .map(|(key, value)| {
                (
                    key.as_inline().unwrap().as_small().unwrap(),
                    value.as_inline().unwrap().as_small().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            actual,
            (0..10).map(|key| (key, 90 - key)).collect::<Vec<_>>()
        );
        assert!(report.key_comparisons <= 40);
    }
    assert!(saw_nonsemantic_physical_order);

    let rows = (0..10)
        .map(|key| PreplannedRow::new(MapKeyHash64::from_raw(17), small(key), small(90 - key)))
        .collect();
    let mut workspace = PersistentSemanticWorkspace::default();
    let map = match OtpHamtMap::build_preplanned(rows, &PersistentSemantics, &mut workspace) {
        Ok(map) => map,
        Err(_) => panic!("forced collision store must build"),
    };
    let collision_store = PersistentMapStore {
        vm: vm.clone(),
        order_lineage: raw_hamt_order_lineage(),
        map,
    };
    assert_eq!(
        collision_store.observe().unwrap().maximum_collision_width,
        10
    );
    let (collision_order, _) = collision_store
        .scope(&vm)
        .unwrap()
        .materialize_beam_key_order()
        .unwrap();
    let collision_values: Vec<_> = collision_order
        .rows()
        .iter()
        .map(|(_, value)| value.as_inline().unwrap().as_small().unwrap())
        .collect();
    assert_eq!(collision_values, expected_values);
}

#[test]
fn ordered_materialization_faults_leave_store_and_root_owners_unchanged() {
    let domains = TestDomains::new();
    let (first_key, first_key_probe) = domains.proper_list(&(0..64).collect::<Vec<_>>());
    let (first_value, first_value_probe) = domains.tuple_of_smalls(&[1, 2]);
    let (second_key, second_key_probe) = domains.proper_list(&(1..65).collect::<Vec<_>>());
    let (second_value, second_value_probe) =
        domains.native_record_of_smalls("fault_value_module", "fault_value", false, &[("v", 3)]);
    let probes = [
        first_key_probe,
        first_value_probe,
        second_key_probe,
        second_value_probe,
    ];
    let store = PersistentMapStore::from_hamt_pairs_last_wins(
        domains.vm.clone(),
        vec![(first_key, first_value), (second_key, second_value)],
    )
    .unwrap();

    for ordinal in 0..4 {
        let fault = PersistentMapFault::BeforeOrderedMaterializationReserve { ordinal };
        arm_fault(fault);
        let error = match store
            .scope(&domains.vm)
            .unwrap()
            .materialize_beam_key_order()
        {
            Ok(_) => panic!("ordered reserve fault must reject"),
            Err(error) => error,
        };
        assert_eq!(error, PersistentMapRejection::fault_injected(fault));
        assert!(probes.iter().all(|probe| probe.strong_count() == 1));
        assert_eq!(store.len(), 2);
    }

    arm_semantic_reserve_fault(0);
    assert!(matches!(
        store
            .scope(&domains.vm)
            .unwrap()
            .materialize_beam_key_order(),
        Err(PersistentMapRejection::Storage { .. })
    ));
    assert_eq!(clear_semantic_reserve_fault(), (false, 1));
    assert!(probes.iter().all(|probe| probe.strong_count() == 1));

    for cloned in 1..=4 {
        let fault = PersistentMapFault::AfterOrderedMaterializationRootClone { cloned };
        arm_fault(fault);
        let error = match store
            .scope(&domains.vm)
            .unwrap()
            .materialize_beam_key_order()
        {
            Ok(_) => panic!("ordered clone fault must reject"),
            Err(error) => error,
        };
        assert_eq!(error, PersistentMapRejection::fault_injected(fault));
        assert!(probes.iter().all(|probe| probe.strong_count() == 1));
        assert_eq!(store.len(), 2);
    }

    let (materialization, _) = store
        .scope(&domains.vm)
        .unwrap()
        .materialize_beam_key_order()
        .unwrap();
    assert_eq!(materialization.len(), 2);
    drop(materialization);
    drop(store);
    assert!(probes.iter().all(|probe| probe.upgrade().is_none()));
}

#[test]
fn cursor_retains_only_a_bounded_path_and_visits_every_entry_once() {
    let vm = VmIdentityDomain::new();
    let pairs = (0..256)
        .map(|value| (small(value), small(value * 10)))
        .collect();
    let store = PersistentMapStore::from_hamt_pairs_last_wins(vm, pairs).unwrap();
    let mut cursor = store.cursor().unwrap();
    let mut seen = HashSet::new();
    while let Some((key, value)) = cursor.current() {
        let key = key.as_inline().unwrap().as_small().unwrap();
        let value = value.as_inline().unwrap().as_small().unwrap();
        assert_eq!(value, key * 10);
        assert!(seen.insert(key));
        cursor.advance().unwrap();
    }
    assert_eq!(seen.len(), 256);
    assert_eq!(cursor.heap_reserved_bytes(), 0);
    assert_eq!(cursor.inline_bytes(), 968);
    let observation = store.observe().unwrap();
    assert_eq!(observation.entries, 256);
    assert_eq!(observation.entry_allocations, 256);
    assert!(observation.maximum_path_depth <= 16);
}

#[test]
fn replacement_and_removal_retire_only_unreferenced_value_cohorts() {
    let domains = TestDomains::new();
    let (old_value, old_probe) = domains.tuple_of_smalls(&[10]);
    let first = PersistentMapStore::new_hamt_dynamic(domains.vm.clone())
        .scope(&domains.vm)
        .unwrap()
        .put(small(1), old_value)
        .unwrap()
        .store;
    let first_observation = first.observe().unwrap();
    assert_eq!(first_observation.vm_domain_arc_edges, 1);
    assert_eq!(first_observation.fragment_backing_arc_edges, 1);
    assert_eq!(first_observation.portable_atom_arc_edges, 0);
    assert_eq!(first_observation.hamt_arc_edges, 2);
    assert_eq!(first_observation.fragment_roots, 1);
    assert!(first_observation.fragment_requested_bytes > 0);
    assert!(first_observation.fragment_requested_allocations > 0);
    let (new_value, new_probe) = domains.tuple_of_smalls(&[20]);
    let second = first
        .scope(&domains.vm)
        .unwrap()
        .put(small(1), new_value)
        .unwrap()
        .store;
    assert!(old_probe.upgrade().is_some());
    assert!(new_probe.upgrade().is_some());
    drop(first);
    assert!(old_probe.upgrade().is_none());
    assert!(new_probe.upgrade().is_some());

    let removed = second
        .scope(&domains.vm)
        .unwrap()
        .remove(&small(1))
        .unwrap()
        .store;
    assert!(new_probe.upgrade().is_some());
    drop(second);
    assert!(new_probe.upgrade().is_none());
    assert!(removed.is_empty());
}

#[test]
fn lookup_and_cursor_handles_pin_removed_cohorts_only_until_handle_drop() {
    let domains = TestDomains::new();
    let (key, key_probe) = domains.tuple_of_smalls(&[1]);
    let (value, value_probe) = domains.proper_list(&[2, 3]);
    let store = PersistentMapStore::new_hamt_dynamic(domains.vm.clone())
        .scope(&domains.vm)
        .unwrap()
        .put(key, value)
        .unwrap()
        .store;
    let lookup_key = domains.tuple_of_smalls(&[1]).0;
    let lookup = store
        .scope(&domains.vm)
        .unwrap()
        .get(&lookup_key)
        .unwrap()
        .0
        .unwrap();
    drop(lookup_key);
    let cursor = store.cursor().unwrap();
    let removed = store
        .scope(&domains.vm)
        .unwrap()
        .remove(lookup.key())
        .unwrap()
        .store;
    assert!(removed.is_empty());
    drop(store);
    assert!(key_probe.upgrade().is_some());
    assert!(value_probe.upgrade().is_some());
    drop(lookup);
    assert!(key_probe.upgrade().is_some(), "cursor still owns the entry");
    assert!(
        value_probe.upgrade().is_some(),
        "cursor still owns the entry"
    );
    drop(cursor);
    assert!(key_probe.upgrade().is_none());
    assert!(value_probe.upgrade().is_none());
}

#[test]
fn fault_matrix_preserves_source_and_retires_candidates_once() {
    let domains = TestDomains::new();
    {
        let fault = PersistentMapFault::BeforeKernelMutation;
        let store = PersistentMapStore::new_hamt_dynamic(domains.vm.clone());
        let (key, key_probe) = domains.tuple_of_smalls(&[1]);
        let (value, value_probe) = domains.tuple_of_smalls(&[2]);
        arm_fault(fault);
        assert_eq!(
            store
                .scope(&domains.vm)
                .unwrap()
                .put(key, value)
                .err()
                .unwrap(),
            PersistentMapRejection::fault_injected(fault)
        );
        assert!(store.is_empty());
        assert!(key_probe.upgrade().is_none());
        assert!(value_probe.upgrade().is_none());
    }

    let base = PersistentMapStore::from_hamt_pairs_last_wins(
        domains.vm.clone(),
        vec![(small(1), small(10)), (small(2), small(20))],
    )
    .unwrap();
    let (replacement, replacement_probe) = domains.tuple_of_smalls(&[30]);
    arm_fault(PersistentMapFault::BeforeKernelMutation);
    assert_eq!(
        base.scope(&domains.vm)
            .unwrap()
            .put(small(1), replacement)
            .err()
            .unwrap(),
        PersistentMapRejection::fault_injected(PersistentMapFault::BeforeKernelMutation)
    );
    assert_small(
        base.scope(&domains.vm)
            .unwrap()
            .get(&small(1))
            .unwrap()
            .0
            .unwrap()
            .value(),
        10,
    );
    assert!(replacement_probe.upgrade().is_none());

    arm_fault(PersistentMapFault::BeforeKernelMutation);
    assert_eq!(
        base.scope(&domains.vm)
            .unwrap()
            .remove(&small(2))
            .err()
            .unwrap(),
        PersistentMapRejection::fault_injected(PersistentMapFault::BeforeKernelMutation)
    );
    assert_eq!(base.len(), 2);
    assert!(
        base.scope(&domains.vm)
            .unwrap()
            .get(&small(2))
            .unwrap()
            .0
            .is_some()
    );
}

proptest! {
    #[test]
    fn property_fragment_structural_maps_match_direct_store(
        left_pairs in prop::collection::vec((-20_i64..20, -100_i64..100), 0..12),
        right_pairs in prop::collection::vec((-20_i64..20, -100_i64..100), 0..12),
        left_rotation in 0_usize..12,
        right_rotation in 0_usize..12,
        left_reverse in any::<bool>(),
        right_reverse in any::<bool>(),
        left_hamt in any::<bool>(),
        right_hamt in any::<bool>(),
    ) {
        let domains = TestDomains::new();
        let left_model = left_pairs.into_iter().collect::<std::collections::BTreeMap<_, _>>();
        let right_model = right_pairs.into_iter().collect::<std::collections::BTreeMap<_, _>>();
        let mut left_pairs = left_model.into_iter().collect::<Vec<_>>();
        let mut right_pairs = right_model.into_iter().collect::<Vec<_>>();
        if !left_pairs.is_empty() {
            let len = left_pairs.len();
            left_pairs.rotate_left(left_rotation % len);
        }
        if !right_pairs.is_empty() {
            let len = right_pairs.len();
            right_pairs.rotate_left(right_rotation % len);
        }
        if left_reverse {
            left_pairs.reverse();
        }
        if right_reverse {
            right_pairs.reverse();
        }
        let (left_fragment, left_probe) = if left_hamt && !left_pairs.is_empty() {
            domains.hamt_map_of_small_pairs(&left_pairs)
        } else {
            domains.flat_map_of_small_pairs(&left_pairs)
        };
        let (right_fragment, right_probe) = if right_hamt && !right_pairs.is_empty() {
            domains.hamt_map_of_small_pairs(&right_pairs)
        } else {
            domains.flat_map_of_small_pairs(&right_pairs)
        };
        let left_direct = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            left_pairs
                .iter()
                .map(|(key, value)| (small(*key), small(*value)))
                .collect(),
        ).unwrap().into_nested_root(&domains.vm).unwrap();
        let right_direct = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            right_pairs
                .iter()
                .map(|(key, value)| (small(*key), small(*value)))
                .collect(),
        ).unwrap().into_nested_root(&domains.vm).unwrap();
        let mut workspace = PersistentSemanticWorkspace::default();
        let actual = workspace.compare_roots(&left_fragment, &right_fragment).unwrap();
        prop_assert_eq!(
            workspace.compare_roots(&right_fragment, &left_fragment).unwrap(),
            actual.reverse()
        );
        prop_assert_eq!(
            workspace.compare_roots(&left_fragment, &right_direct).unwrap(),
            actual
        );
        prop_assert_eq!(
            workspace.compare_roots(&right_direct, &left_fragment).unwrap(),
            actual.reverse()
        );
        prop_assert_eq!(
            workspace.compare_roots(&left_direct, &right_fragment).unwrap(),
            actual
        );
        prop_assert_eq!(
            workspace.compare_roots(&right_fragment, &left_direct).unwrap(),
            actual.reverse()
        );
        for (fragment, direct) in [
            (&left_fragment, &left_direct),
            (&right_fragment, &right_direct),
        ] {
            prop_assert_eq!(
                workspace.compare_roots(fragment, direct).unwrap(),
                Ordering::Equal
            );
            prop_assert_eq!(
                workspace.hash_root(&FixedMapKeyState, fragment).unwrap(),
                workspace.hash_root(&FixedMapKeyState, direct).unwrap()
            );
        }
        drop((left_fragment, right_fragment, left_direct, right_direct));
        prop_assert!(left_probe.upgrade().is_none());
        prop_assert!(right_probe.upgrade().is_none());
    }

    #[test]
    fn property_fragment_local_fun_environments_match_length_then_lexical_order(
        left_env in prop::collection::vec(-100_i64..100, 0..12),
        right_env in prop::collection::vec(-100_i64..100, 0..12),
    ) {
        let domains = TestDomains::new();
        let module = atom_registry::intern_atom(&Atom::known("property_fragment_fun_module"));
        let function = atom_registry::intern_atom(&Atom::known("property_fragment_fun_function"));
        let (left, left_probe) = domains.fun_of_smalls(
            FunKind::Local,
            module.atom().as_str(),
            function.atom().as_str(),
            3,
            17,
            9,
            -4,
            81,
            None,
            false,
            &left_env,
        );
        let (right, right_probe) = domains.fun_of_smalls(
            FunKind::Local,
            module.atom().as_str(),
            function.atom().as_str(),
            3,
            200,
            9,
            42,
            81,
            Some([0xa5; 16]),
            true,
            &right_env,
        );
        let mut workspace = PersistentSemanticWorkspace::default();
        // OTP utils.c compares fun_num_free before comparing env terms.
        prop_assert_eq!(
            workspace.compare_roots(&left, &right).unwrap(),
            left_env.len().cmp(&right_env.len())
                .then_with(|| left_env.cmp(&right_env))
        );
        drop((left, right));
        prop_assert!(left_probe.upgrade().is_none());
        prop_assert!(right_probe.upgrade().is_none());
    }

    #[test]
    fn property_nested_store_order_is_symmetric(
        left_pairs in prop::collection::vec((-20_i64..20, -100_i64..100), 0..12),
        right_pairs in prop::collection::vec((-20_i64..20, -100_i64..100), 0..12),
    ) {
        let vm = VmIdentityDomain::new();
        let left = PersistentMapStore::from_hamt_pairs_last_wins(
            vm.clone(),
            left_pairs
                .iter()
                .map(|(key, value)| (small(*key), small(*value)))
                .collect(),
        ).unwrap().into_nested_root(&vm).unwrap();
        let right = PersistentMapStore::from_hamt_pairs_last_wins(
            vm.clone(),
            right_pairs
                .iter()
                .map(|(key, value)| (small(*key), small(*value)))
                .collect(),
        ).unwrap().into_nested_root(&vm).unwrap();
        let mut workspace = PersistentSemanticWorkspace::default();
        let actual = workspace.compare_roots(&left, &right).unwrap();
        prop_assert_eq!(
            workspace.compare_roots(&right, &left).unwrap(),
            actual.reverse()
        );
        if actual == Ordering::Equal {
            prop_assert_eq!(
                workspace.hash_root(&FixedMapKeyState, &left).unwrap(),
                workspace.hash_root(&FixedMapKeyState, &right).unwrap()
            );
        }
    }

    #[test]
    fn property_binary_significant_bits_match_store_lookup(
        bytes in any::<[u8; 16]>(),
        bit_len in 0_u64..=128,
    ) {
        let domains = TestDomains::new();
        let (key, key_probe) = domains.inline_binary(&bytes, bit_len);

        let mut query_bytes = bytes;
        if !bit_len.is_multiple_of(8) {
            let final_index = usize::try_from(bit_len / 8).unwrap();
            let significant = u8::try_from(bit_len % 8).unwrap();
            let mask = u8::MAX << (8 - significant);
            query_bytes[final_index] = (query_bytes[final_index] & mask) | !mask;
        }
        let (query, query_probe) = domains.inline_binary(&query_bytes, bit_len);
        prop_assert!(semantic_equal(&key, &query).unwrap().0);
        let store = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(key, small(1))],
        ).unwrap();
        prop_assert!(store.scope(&domains.vm).unwrap().get(&query).unwrap().0.is_some());
        drop((query, store));
        prop_assert!(key_probe.upgrade().is_none());
        prop_assert!(query_probe.upgrade().is_none());
    }

    #[test]
    fn property_resource_identity_materialization_ignores_insertion_order(
        rotation in 0_usize..6,
        reverse in any::<bool>(),
    ) {
        let domains = TestDomains::new();
        let drops = Arc::new(AtomicUsize::new(0));
        let resources: Vec<_> = (0..6)
            .map(|_| counted_resource(Arc::clone(&drops)))
            .collect();
        let mut indices: Vec<_> = (0..resources.len()).collect();
        indices.rotate_left(rotation);
        if reverse {
            indices.reverse();
        }
        let store = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            indices
                .into_iter()
                .map(|index| {
                    (
                        domains.resource(resources[index].clone()).0,
                        small(i64::try_from(index).unwrap()),
                    )
                })
                .collect(),
        ).unwrap();
        let materialization = store.scope(&domains.vm).unwrap()
            .materialize_beam_key_order().unwrap().0;
        let actual: Vec<_> = materialization.rows().iter().map(|(_, value)| {
            usize::try_from(value.as_inline().unwrap().as_small().unwrap()).unwrap()
        }).collect();
        let mut expected: Vec<_> = (0..resources.len()).collect();
        expected.sort_by_key(|index| resources[*index].as_ptr().addr());
        prop_assert_eq!(actual, expected);
        drop((materialization, store, resources));
        prop_assert_eq!(drops.load(AtomicOrdering::Relaxed), 6);
    }

    #[test]
    fn property_vm_local_identity_shells_match_independent_source(
        first in 0_u32..(1_u32 << 18),
        tail in prop::collection::vec(any::<u32>(), 0..erly_symbols::REF_MAX_IDS),
        port_id in 0_u64..(1_u64 << 60),
        pid_id in 0_u32..(1_u32 << 28),
        pid_serial in any::<u32>(),
    ) {
        let domains = TestDomains::new();
        let mut words = Vec::with_capacity(tail.len() + 1);
        words.push(first);
        words.extend(tail);
        if let Some(marker) = words.get_mut(1) {
            *marker &= !((1_u32 << 16) | (1_u32 << 17));
        }
        let (reference, reference_probe) = domains.local_ref(&words);
        let reference_oracle = IndependentSemanticSource {
            nodes: vec![IndependentNode::LocalIdentity(
                SemanticLocalIdentity::reference(&words).unwrap(),
            )],
            root: 0,
        };
        let reference_source = PersistentRootSemanticSource::new(&reference).unwrap();
        prop_assert!(exact_semantic_equal(&reference_source, &reference_oracle).unwrap().0);
        prop_assert_eq!(
            exact_semantic_hash(&FixedMapKeyState, &reference_source).unwrap().0,
            exact_semantic_hash(&FixedMapKeyState, &reference_oracle).unwrap().0
        );

        let (port, port_probe) = domains.local_port(port_id);
        let (pid, pid_probe) = domains.local_pid(pid_id, pid_serial);
        let store = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(pid, small(3)), (port, small(2)), (reference, small(1))],
        ).unwrap();
        let (query, query_probe) = domains.local_ref(&words);
        prop_assert_eq!(
            store.scope(&domains.vm).unwrap().get(&query).unwrap().0
                .unwrap().value().as_inline().unwrap().as_small(),
            Some(1)
        );
        let materialization = store.scope(&domains.vm).unwrap()
            .materialize_beam_key_order().unwrap().0;
        let values: Vec<_> = materialization.rows().iter().map(|(_, value)| {
            value.as_inline().unwrap().as_small().unwrap()
        }).collect();
        prop_assert_eq!(values, vec![1, 2, 3]);
        drop((query, materialization, store));
        for probe in [reference_probe, port_probe, pid_probe, query_probe] {
            prop_assert!(probe.upgrade().is_none());
        }
    }

    #[test]
    fn property_local_magic_shells_match_ordinary_refs_and_store_versions(
        first in 0_u32..(1_u32 << 18),
        tail in prop::collection::vec(any::<u32>(), 0..erly_symbols::REF_MAX_IDS),
    ) {
        let domains = TestDomains::new();
        let mut words = Vec::with_capacity(tail.len() + 1);
        words.push(first);
        words.extend(tail);
        if let Some(marker) = words.get_mut(1) {
            *marker &= !((1_u32 << 16) | (1_u32 << 17));
        }

        let (magic, magic_probe) = domains.magic_ref(
            domains.vm.mint_ref_words(&words).unwrap(),
            MagicPayload::new(Arc::new(())),
        );
        let (ordinary, ordinary_probe) = domains.local_ref(&words);
        let magic_source = PersistentRootSemanticSource::new(&magic).unwrap();
        let ordinary_source = PersistentRootSemanticSource::new(&ordinary).unwrap();
        prop_assert!(exact_semantic_equal(&magic_source, &ordinary_source).unwrap().0);
        prop_assert_eq!(
            exact_semantic_compare(&magic_source, &ordinary_source).unwrap().0,
            Ordering::Equal
        );
        prop_assert_eq!(
            exact_semantic_hash(&FixedMapKeyState, &magic_source).unwrap().0,
            exact_semantic_hash(&FixedMapKeyState, &ordinary_source).unwrap().0
        );

        let store = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(magic, small(1)), (ordinary, small(2))],
        ).unwrap();
        prop_assert_eq!(store.len(), 1);
        let (query, query_probe) = domains.magic_ref(
            domains.vm.mint_ref_words(&words).unwrap(),
            MagicPayload::new(Arc::new(())),
        );
        prop_assert_eq!(
            store.scope(&domains.vm).unwrap().get(&query).unwrap().0
                .unwrap().value().as_inline().unwrap().as_small(),
            Some(2)
        );
        let materialization = store.scope(&domains.vm).unwrap()
            .materialize_beam_key_order().unwrap().0;
        prop_assert_eq!(
            materialization.rows()[0].1.as_inline().unwrap().as_small(),
            Some(2)
        );
        drop((query, materialization, store));
        for probe in [magic_probe, ordinary_probe, query_probe] {
            prop_assert!(probe.upgrade().is_none());
        }
    }

    #[test]
    fn property_ordered_materialization_matches_last_wins_btree_order(
        pairs in prop::collection::vec((-1000_i64..1000, -1000_i64..1000), 0..128)
    ) {
        let vm = VmIdentityDomain::new();
        let store = PersistentMapStore::from_hamt_pairs_last_wins(
            vm.clone(),
            pairs
                .iter()
                .map(|(key, value)| (small(*key), small(*value)))
                .collect(),
        ).unwrap();
        let model: std::collections::BTreeMap<_, _> = pairs.into_iter().collect();
        let (materialization, report) = store
            .scope(&vm)
            .unwrap()
            .materialize_beam_key_order()
            .unwrap();
        let actual: Vec<_> = materialization
            .rows()
            .iter()
            .map(|(key, value)| {
                (
                    key.as_inline().unwrap().as_small().unwrap(),
                    value.as_inline().unwrap().as_small().unwrap(),
                )
            })
            .collect();
        prop_assert_eq!(actual, model.into_iter().collect::<Vec<_>>());
        let comparison_bound = if report.len < 2 {
            0
        } else {
            report.len * usize::try_from(report.len.next_power_of_two().ilog2()).unwrap()
        };
        prop_assert!(usize::try_from(report.key_comparisons).unwrap() <= comparison_bound);
        prop_assert_eq!(report.root_clone_operations, u64::try_from(report.len * 2).unwrap());
        prop_assert_eq!(report.key_root_clone_operations, u64::try_from(report.len).unwrap());
        prop_assert_eq!(report.value_root_clone_operations, u64::try_from(report.len).unwrap());
    }

    #[test]
    fn property_exact_store_compare_is_symmetric(
        left_pairs in prop::collection::vec((-100_i64..100, -100_i64..100), 0..64),
        right_pairs in prop::collection::vec((-100_i64..100, -100_i64..100), 0..64),
    ) {
        let vm = VmIdentityDomain::new();
        let left = PersistentMapStore::from_hamt_pairs_last_wins(
            vm.clone(),
            left_pairs
                .iter()
                .map(|(key, value)| (small(*key), small(*value)))
                .collect(),
        ).unwrap();
        let right = PersistentMapStore::from_hamt_pairs_last_wins(
            vm.clone(),
            right_pairs
                .iter()
                .map(|(key, value)| (small(*key), small(*value)))
                .collect(),
        ).unwrap();
        let (actual, report) = left.scope(&vm).unwrap()
            .compare_store_exact(&right).unwrap();
        prop_assert_eq!(
            right.scope(&vm).unwrap().compare_store_exact(&left).unwrap().0,
            actual.reverse()
        );
        prop_assert_eq!(report.root_clone_operations, 0);
        prop_assert_eq!(report.owner_clone_operations, 0);
    }

    #[test]
    fn property_last_wins_matches_btree_model(
        pairs in prop::collection::vec((-1000_i64..1000, -1000_i64..1000), 0..200)
    ) {
        let vm = VmIdentityDomain::new();
        let store = PersistentMapStore::from_hamt_pairs_last_wins(
            vm.clone(),
            pairs
                .iter()
                .map(|(key, value)| (small(*key), small(*value)))
                .collect(),
        ).unwrap();
        let model: std::collections::BTreeMap<_, _> = pairs.into_iter().collect();
        prop_assert_eq!(store.len(), model.len());
        for (key, value) in model {
            let found = store.scope(&vm).unwrap().get(&small(key)).unwrap().0.unwrap();
            prop_assert_eq!(found.value().as_inline().unwrap().as_small(), Some(value));
        }
    }

    #[test]
    fn property_compound_lists_are_representation_neutral_keys(
        values in prop::collection::vec(-10_000_i64..10_000, 1..64)
    ) {
        let domains = TestDomains::new();
        let (stored_key, _) = domains.proper_list(&values);
        let (query_key, _) = domains.proper_list(&values);
        let routing = FixedMapKeyState;
        prop_assert!(semantic_equal(&stored_key, &query_key).unwrap().0);
        prop_assert_eq!(
            semantic_hash(&routing, &stored_key).unwrap().0,
            semantic_hash(&routing, &query_key).unwrap().0
        );
        let store = PersistentMapStore::new_hamt_dynamic(domains.vm.clone())
            .scope(&domains.vm)
            .unwrap()
            .put(stored_key, small(1))
            .unwrap()
            .store;
        prop_assert!(
            store
                .scope(&domains.vm)
                .unwrap()
                .get(&query_key)
                .unwrap()
                .0
            .is_some()
        );
    }

    #[test]
    fn property_boxed_numeric_semantics_match_independent_source(
        integer in any::<i64>().prop_filter(
            "integer must require the boxed i60 form",
            |value| !(crate::fixnum::FIXNUM_MIN..=crate::fixnum::FIXNUM_MAX).contains(value),
        ),
        float_bits in any::<u64>().prop_filter(
            "float must be a valid finite BEAM value",
            |bits| f64::from_bits(*bits).is_finite(),
        ),
    ) {
        let domains = TestDomains::new();
        let routing = FixedMapKeyState;
        let big = NumBigInt::from(integer);
        let independent_big = IndependentSemanticSource {
            nodes: vec![IndependentNode::BigInt(big.clone())],
            root: 0,
        };
        let (fragment_big, _) = domains.boxed_bigint(&big);
        let fragment_big_source =
            PersistentRootSemanticSource::new(&fragment_big).unwrap();
        prop_assert!(
            exact_semantic_equal(&fragment_big_source, &independent_big)
                .unwrap()
                .0
        );
        prop_assert_eq!(
            exact_semantic_hash(&routing, &fragment_big_source).unwrap().0,
            exact_semantic_hash(&routing, &independent_big).unwrap().0
        );

        let float = f64::from_bits(float_bits);
        let independent_float = IndependentSemanticSource {
            nodes: vec![IndependentNode::Float(float)],
            root: 0,
        };
        let (fragment_float, _) = domains.boxed_float(float);
        let fragment_float_source =
            PersistentRootSemanticSource::new(&fragment_float).unwrap();
        prop_assert!(
            exact_semantic_equal(&fragment_float_source, &independent_float)
                .unwrap()
                .0
        );
        prop_assert_eq!(
            exact_semantic_hash(&routing, &fragment_float_source).unwrap().0,
            exact_semantic_hash(&routing, &independent_float).unwrap().0
        );
    }
}

#[test]
fn persistent_map_miri_path_copy_fault_and_terminal_matrix() {
    let domains = TestDomains::new();
    let (key, key_probe) = domains.proper_list(&[1, 2, 3]);
    let (value, value_probe) = domains.dag_tuple(true);
    let first = PersistentMapStore::new_hamt_dynamic(domains.vm.clone())
        .scope(&domains.vm)
        .unwrap()
        .put(key, value)
        .unwrap()
        .store;
    let observation = first.observe().unwrap();
    assert_eq!(observation.fragment_backing_arc_edges, 2);
    let clone = first.clone();
    let (replacement, replacement_probe) = domains.improper_list(4, 5);
    arm_fault(PersistentMapFault::BeforeKernelMutation);
    assert_eq!(
        first
            .scope(&domains.vm)
            .unwrap()
            .put(small(9), replacement)
            .err()
            .unwrap()
            .cause(),
        &PersistentMapRejection::fault_injected(PersistentMapFault::BeforeKernelMutation)
    );
    assert!(replacement_probe.upgrade().is_none());
    drop(first);
    assert!(key_probe.upgrade().is_some());
    assert!(value_probe.upgrade().is_some());
    drop(clone);
    assert!(key_probe.upgrade().is_none());
    assert!(value_probe.upgrade().is_none());

    let empty = PersistentMapStore::new_hamt_dynamic(domains.vm.clone());
    let (faulted_record, faulted_probe) = domains.native_record_dag(true);
    arm_fault(PersistentMapFault::BeforeKernelMutation);
    assert_eq!(
        empty
            .scope(&domains.vm)
            .unwrap()
            .put(faulted_record, small(1))
            .err()
            .unwrap(),
        PersistentMapRejection::fault_injected(PersistentMapFault::BeforeKernelMutation)
    );
    assert!(empty.is_empty());
    assert!(faulted_probe.upgrade().is_none());

    let (record_key, record_key_probe) = domains.native_record_dag(false);
    let (record_value, record_value_probe) = domains.native_record_of_smalls(
        "miri_record_module",
        "miri_record_name",
        false,
        &[("field", 9)],
    );
    let record_store = empty
        .scope(&domains.vm)
        .unwrap()
        .put(record_key, record_value)
        .unwrap()
        .store;
    let record_clone = record_store.clone();
    drop(record_store);
    assert!(record_key_probe.upgrade().is_some());
    assert!(record_value_probe.upgrade().is_some());
    drop(record_clone);
    assert!(record_key_probe.upgrade().is_none());
    assert!(record_value_probe.upgrade().is_none());
}

#[test]
fn persistent_map_binary_miri_fault_and_retirement_matrix() {
    let domains = TestDomains::new();
    let bytes = (0_u8..65).collect::<Vec<_>>();
    let (key, key_probe) = domains.leased_binary(
        BinaryStorage::ordinary(Arc::from(bytes.clone())),
        ObjectKind::Binary,
        520,
        0,
    );
    let store =
        PersistentMapStore::from_hamt_pairs_last_wins(domains.vm.clone(), vec![(key, small(1))])
            .unwrap();
    let retained = store.clone();
    let (replacement, replacement_probe) = domains.leased_binary(
        BinaryStorage::ordinary(Arc::from(bytes.clone())),
        ObjectKind::Binary,
        520,
        0,
    );
    arm_fault(PersistentMapFault::BeforeKernelMutation);
    let failure = store
        .scope(&domains.vm)
        .unwrap()
        .put(replacement, small(2))
        .err()
        .unwrap();
    assert_eq!(
        failure.cause(),
        &PersistentMapRejection::fault_injected(PersistentMapFault::BeforeKernelMutation)
    );
    let (_, replacement, value) = failure.into_parts();
    assert_eq!(store.observe().unwrap().binary_lease_count, 1);
    assert!(replacement_probe.upgrade().is_some());
    drop((replacement, value));
    assert!(replacement_probe.upgrade().is_none());

    let (replacement, replacement_probe) = domains.leased_binary(
        BinaryStorage::ordinary(Arc::from(bytes.clone())),
        ObjectKind::Binary,
        520,
        0,
    );
    let updated = store
        .scope(&domains.vm)
        .unwrap()
        .put(replacement, small(3))
        .unwrap();
    let PersistentMapMutation {
        store: updated_store,
        previous,
        unused,
        ..
    } = updated;
    assert!(previous.is_some());
    assert!(unused.is_none());
    drop((store, previous));
    assert!(key_probe.upgrade().is_some());
    drop(retained);
    assert!(key_probe.upgrade().is_none());

    let (query, query_probe) = domains.leased_binary(
        BinaryStorage::ordinary(Arc::from(bytes)),
        ObjectKind::Binary,
        520,
        0,
    );
    let removed = updated_store
        .scope(&domains.vm)
        .unwrap()
        .remove(&query)
        .unwrap();
    assert!(removed.report.removed);
    let PersistentMapMutation {
        store: empty,
        removed,
        ..
    } = removed;
    assert!(empty.is_empty());
    drop((query, updated_store));
    assert!(query_probe.upgrade().is_none());
    assert!(replacement_probe.upgrade().is_some());
    drop(removed);
    assert!(replacement_probe.upgrade().is_none());
    drop(empty);
}

#[test]
fn persistent_map_ordered_materialization_miri_lifecycle_and_fault_matrix() {
    let domains = TestDomains::new();
    let (key, key_probe) = domains.nested_native_record();
    let (value, value_probe) = domains.native_record_dag(true);
    let store =
        PersistentMapStore::from_hamt_pairs_last_wins(domains.vm.clone(), vec![(key, value)])
            .unwrap();

    arm_fault(PersistentMapFault::BeforeOrderedMaterializationReserve { ordinal: 2 });
    let reserve_error = match store
        .scope(&domains.vm)
        .unwrap()
        .materialize_beam_key_order()
    {
        Ok(_) => panic!("Miri reserve fault must reject"),
        Err(error) => error,
    };
    assert_eq!(
        reserve_error,
        PersistentMapRejection::fault_injected(
            PersistentMapFault::BeforeOrderedMaterializationReserve { ordinal: 2 }
        )
    );
    arm_fault(PersistentMapFault::AfterOrderedMaterializationRootClone { cloned: 2 });
    let clone_error = match store
        .scope(&domains.vm)
        .unwrap()
        .materialize_beam_key_order()
    {
        Ok(_) => panic!("Miri clone fault must reject"),
        Err(error) => error,
    };
    assert_eq!(
        clone_error,
        PersistentMapRejection::fault_injected(
            PersistentMapFault::AfterOrderedMaterializationRootClone { cloned: 2 }
        )
    );
    assert_eq!(key_probe.strong_count(), 1);
    assert_eq!(value_probe.strong_count(), 1);

    let (materialization, report) = store
        .scope(&domains.vm)
        .unwrap()
        .materialize_beam_key_order()
        .unwrap();
    assert_eq!(report.root_clone_operations, 2);
    drop(store);
    assert!(key_probe.upgrade().is_some());
    assert!(value_probe.upgrade().is_some());
    drop(materialization);
    assert!(key_probe.upgrade().is_none());
    assert!(value_probe.upgrade().is_none());
}

#[test]
fn persistent_map_exact_compare_miri_fault_and_retirement_matrix() {
    let domains = TestDomains::new();
    let drops = Arc::new(AtomicUsize::new(0));
    let first = counted_resource(Arc::clone(&drops));
    let second = counted_resource(Arc::clone(&drops));
    let (left_first, left_first_probe) = domains.resource(first.clone());
    let (left_second, left_second_probe) = domains.resource(second.clone());
    let (right_first, right_first_probe) = domains.resource(first.clone());
    let (right_second, right_second_probe) = domains.resource(second.clone());
    let left = PersistentMapStore::from_hamt_pairs_last_wins(
        domains.vm.clone(),
        vec![(left_second, small(2)), (left_first, small(1))],
    )
    .unwrap();
    let right = PersistentMapStore::from_hamt_pairs_last_wins(
        domains.vm.clone(),
        vec![(right_first, small(1)), (right_second, small(2))],
    )
    .unwrap();
    let first_edges = first.strong_count();
    let second_edges = second.strong_count();

    let fault = PersistentMapFault::BeforeExactCompareSemantic {
        stage: PersistentMapExactCompareSemanticStage::Keys,
    };
    arm_fault(fault);
    assert_eq!(
        left.scope(&domains.vm)
            .unwrap()
            .compare_store_exact(&right)
            .unwrap_err(),
        PersistentMapRejection::fault_injected(fault)
    );
    assert_eq!(first.strong_count(), first_edges);
    assert_eq!(second.strong_count(), second_edges);
    assert_eq!(
        left.scope(&domains.vm)
            .unwrap()
            .compare_store_exact(&right)
            .unwrap()
            .0,
        Ordering::Equal
    );
    assert_eq!(first.strong_count(), first_edges);
    assert_eq!(second.strong_count(), second_edges);
    drop((left, right));
    for probe in [
        left_first_probe,
        left_second_probe,
        right_first_probe,
        right_second_probe,
    ] {
        assert!(probe.upgrade().is_none());
    }
    drop((first, second));
    assert_eq!(drops.load(AtomicOrdering::Relaxed), 2);
}

#[test]
fn persistent_map_exact_compare_never_invokes_hostile_resource_drop() {
    let domains = TestDomains::new();
    let drops = Arc::new(AtomicUsize::new(0));
    let resource = hostile_resource(Arc::clone(&drops));
    let left_root = domains.resource(resource.clone()).0;
    let right_root = domains.resource(resource.clone()).0;
    let left = PersistentMapStore::from_hamt_pairs_last_wins(
        domains.vm.clone(),
        vec![(left_root, small(1))],
    )
    .unwrap();
    let right = PersistentMapStore::from_hamt_pairs_last_wins(
        domains.vm.clone(),
        vec![(right_root, small(1))],
    )
    .unwrap();
    drop(resource);
    assert_eq!(
        left.scope(&domains.vm)
            .unwrap()
            .compare_store_exact(&right)
            .unwrap()
            .0,
        Ordering::Equal
    );
    assert_eq!(drops.load(AtomicOrdering::Relaxed), 0);
    drop(left);
    assert_eq!(drops.load(AtomicOrdering::Relaxed), 0);
    drop(right);
    assert_eq!(drops.load(AtomicOrdering::Relaxed), 1);
}

#[test]
fn persistent_map_exact_compare_size_key_value_and_accounting_are_exact() {
    let vm = VmIdentityDomain::new();
    let empty = PersistentMapStore::new_hamt_dynamic(vm.clone());
    let one =
        PersistentMapStore::from_hamt_pairs_last_wins(vm.clone(), vec![(small(1), small(100))])
            .unwrap();
    let (size_ordering, size_report) = empty.scope(&vm).unwrap().compare_store_exact(&one).unwrap();
    assert_eq!(size_ordering, Ordering::Less);
    assert_eq!(size_report.left_len, 0);
    assert_eq!(size_report.right_len, 1);
    assert_eq!(size_report.transient_known_payload_bytes, 0);
    assert_eq!(size_report.known_simultaneous_peak_payload_bytes, 0);
    assert_eq!(size_report.key_comparisons, 0);
    assert_eq!(size_report.value_comparisons, 0);

    let left = PersistentMapStore::from_hamt_pairs_last_wins(
        vm.clone(),
        vec![(small(3), small(-100)), (small(1), small(100))],
    )
    .unwrap();
    let right_key = PersistentMapStore::from_hamt_pairs_last_wins(
        vm.clone(),
        vec![(small(4), small(-100)), (small(1), small(-100))],
    )
    .unwrap();
    let (key_ordering, key_report) = left
        .scope(&vm)
        .unwrap()
        .compare_store_exact(&right_key)
        .unwrap();
    assert_eq!(key_ordering, Ordering::Less);
    assert_eq!(key_report.key_comparisons, 2);
    assert_eq!(key_report.value_comparisons, 0);

    let right_value = PersistentMapStore::from_hamt_pairs_last_wins(
        vm.clone(),
        vec![(small(3), small(-99)), (small(1), small(100))],
    )
    .unwrap();
    let (value_ordering, report) = left
        .scope(&vm)
        .unwrap()
        .compare_store_exact(&right_value)
        .unwrap();
    assert_eq!(value_ordering, Ordering::Less);
    assert_eq!(report.key_comparisons, 2);
    assert_eq!(report.value_comparisons, 2);
    assert!(report.left_order_comparisons > 0);
    assert!(report.right_order_comparisons > 0);
    assert!(report.left_entry_ref_capacity >= report.left_len);
    assert!(report.left_order_capacity >= report.left_len);
    assert!(report.right_entry_ref_capacity >= report.right_len);
    assert!(report.right_order_capacity >= report.right_len);
    assert!(report.shared_sort_scratch_capacity >= report.left_len);
    let expected_payload = payload_bytes(
        report.left_entry_ref_capacity,
        size_of::<&OtpHamtEntry<PersistentRoot, PersistentRoot>>(),
    )
    .unwrap()
    .checked_add(payload_bytes(report.left_order_capacity, size_of::<usize>()).unwrap())
    .unwrap()
    .checked_add(
        payload_bytes(
            report.right_entry_ref_capacity,
            size_of::<&OtpHamtEntry<PersistentRoot, PersistentRoot>>(),
        )
        .unwrap(),
    )
    .unwrap()
    .checked_add(payload_bytes(report.right_order_capacity, size_of::<usize>()).unwrap())
    .unwrap()
    .checked_add(payload_bytes(report.shared_sort_scratch_capacity, size_of::<usize>()).unwrap())
    .unwrap()
    .checked_add(report.semantic_work.scratch_peak_known_payload_bytes)
    .unwrap();
    assert_eq!(report.transient_known_payload_bytes, expected_payload);
    assert_eq!(
        report.known_simultaneous_peak_payload_bytes,
        expected_payload
    );
    assert_eq!(report.retained_known_payload_bytes, 0);
    assert_eq!(report.retained_root_slots, 0);
    assert_eq!(report.retained_store_edges, 0);
    assert_eq!(report.retained_vm_edges, 0);
    assert_eq!(report.root_clone_operations, 0);
    assert_eq!(report.owner_clone_operations, 0);
    assert_eq!(report.allocator_header_bytes, None);
    assert_eq!(report.hash_table_bucket_bytes, None);
    assert_eq!(report.rss_bytes, None);
}

#[test]
fn persistent_map_exact_compare_faults_preserve_stores_and_owner_edges() {
    let domains = TestDomains::new();
    let (left_key, left_key_probe) = domains.proper_list(&[1, 2, 3]);
    let (left_value, left_value_probe) = domains.native_record_dag(true);
    let (right_key, right_key_probe) = domains.proper_list(&[1, 2, 3]);
    let (right_value, right_value_probe) = domains.native_record_dag(false);
    let left = PersistentMapStore::from_hamt_pairs_last_wins(
        domains.vm.clone(),
        vec![(left_key, left_value), (small(9), small(90))],
    )
    .unwrap();
    let right = PersistentMapStore::from_hamt_pairs_last_wins(
        domains.vm.clone(),
        vec![(right_key, right_value), (small(9), small(90))],
    )
    .unwrap();
    let probes = [
        left_key_probe,
        left_value_probe,
        right_key_probe,
        right_value_probe,
    ];
    let left_observation = left.observe().unwrap();
    let right_observation = right.observe().unwrap();
    let mut left_cursor = left.cursor().unwrap();
    let mut right_cursor = right.cursor().unwrap();

    for ordinal in 0..5 {
        let fault = PersistentMapFault::BeforeExactCompareReserve { ordinal };
        arm_fault(fault);
        assert_eq!(
            left.scope(&domains.vm)
                .unwrap()
                .compare_store_exact(&right)
                .unwrap_err(),
            PersistentMapRejection::fault_injected(fault)
        );
        assert!(probes.iter().all(|probe| probe.strong_count() == 1));
    }
    for stage in [
        PersistentMapExactCompareSemanticStage::LeftOrder,
        PersistentMapExactCompareSemanticStage::RightOrder,
        PersistentMapExactCompareSemanticStage::Keys,
        PersistentMapExactCompareSemanticStage::Values,
    ] {
        let fault = PersistentMapFault::BeforeExactCompareSemantic { stage };
        arm_fault(fault);
        assert_eq!(
            left.scope(&domains.vm)
                .unwrap()
                .compare_store_exact(&right)
                .unwrap_err(),
            PersistentMapRejection::fault_injected(fault)
        );
        assert!(probes.iter().all(|probe| probe.strong_count() == 1));
    }
    arm_semantic_reserve_fault(0);
    assert!(matches!(
        left.scope(&domains.vm).unwrap().compare_store_exact(&right),
        Err(PersistentMapRejection::Storage { .. })
    ));
    assert_eq!(clear_semantic_reserve_fault(), (false, 1));

    assert_eq!(left.observe().unwrap(), left_observation);
    assert_eq!(right.observe().unwrap(), right_observation);
    while left_cursor.current().is_some() {
        left_cursor.advance().unwrap();
    }
    while right_cursor.current().is_some() {
        right_cursor.advance().unwrap();
    }
    drop((left_cursor, right_cursor, left, right));
    assert!(probes.iter().all(|probe| probe.upgrade().is_none()));
}

#[test]
fn persistent_map_exact_compare_foreign_and_size_precede_faultable_work() {
    let local = TestDomains::new();
    let foreign = TestDomains::new();
    let left = PersistentMapStore::from_hamt_pairs_last_wins(
        local.vm.clone(),
        vec![(small(1), small(10)), (small(2), small(20))],
    )
    .unwrap();
    let foreign_right = PersistentMapStore::from_hamt_pairs_last_wins(
        foreign.vm.clone(),
        vec![(small(1), small(10)), (small(2), small(20))],
    )
    .unwrap();
    let local_right = PersistentMapStore::from_hamt_pairs_last_wins(
        local.vm.clone(),
        vec![(small(1), small(10)), (small(2), small(20))],
    )
    .unwrap();
    let fault = PersistentMapFault::BeforeExactCompareReserve { ordinal: 0 };
    arm_fault(fault);
    assert_eq!(
        left.scope(&local.vm)
            .unwrap()
            .compare_store_exact(&foreign_right)
            .unwrap_err(),
        PersistentMapRejection::ForeignStoreScope
    );
    assert_eq!(
        left.scope(&local.vm)
            .unwrap()
            .compare_store_exact(&local_right)
            .unwrap_err(),
        PersistentMapRejection::fault_injected(fault)
    );

    let shorter = PersistentMapStore::from_hamt_pairs_last_wins(
        local.vm.clone(),
        vec![(small(1), small(10))],
    )
    .unwrap();
    arm_fault(fault);
    assert_eq!(
        shorter
            .scope(&local.vm)
            .unwrap()
            .compare_store_exact(&local_right)
            .unwrap()
            .0,
        Ordering::Less
    );
    assert_eq!(
        left.scope(&local.vm)
            .unwrap()
            .compare_store_exact(&local_right)
            .unwrap_err(),
        PersistentMapRejection::fault_injected(fault)
    );
}

#[test]
fn persistent_map_exact_compare_ignores_routes_collisions_and_versions() {
    let vm = VmIdentityDomain::new();
    let normal = PersistentMapStore::from_hamt_pairs_last_wins(
        vm.clone(),
        (0..16)
            .rev()
            .map(|key| (small(key), small(100 - key)))
            .collect(),
    )
    .unwrap();
    let rows = (0..16)
        .map(|key| PreplannedRow::new(MapKeyHash64::from_raw(41), small(key), small(100 - key)))
        .collect();
    let mut workspace = PersistentSemanticWorkspace::default();
    let map = OtpHamtMap::build_preplanned(rows, &PersistentSemantics, &mut workspace)
        .unwrap_or_else(|_| panic!("forced exact-compare collision store must build"));
    let collision = PersistentMapStore {
        vm: vm.clone(),
        order_lineage: raw_hamt_order_lineage(),
        map,
    };
    assert_eq!(collision.observe().unwrap().maximum_collision_width, 16);
    assert_ne!(
        physical_small_values(&normal),
        physical_small_values(&collision)
    );
    assert_eq!(
        normal
            .scope(&vm)
            .unwrap()
            .compare_store_exact(&collision)
            .unwrap()
            .0,
        Ordering::Equal
    );

    let retained = normal.clone();
    let changed = normal
        .scope(&vm)
        .unwrap()
        .put(small(15), small(-1))
        .unwrap()
        .store;
    assert_eq!(
        changed
            .scope(&vm)
            .unwrap()
            .compare_store_exact(&collision)
            .unwrap()
            .0,
        Ordering::Less
    );
    assert_eq!(
        retained
            .scope(&vm)
            .unwrap()
            .compare_store_exact(&collision)
            .unwrap()
            .0,
        Ordering::Equal
    );
}

#[test]
fn persistent_map_numeric_fragment_miri_faults_and_final_retirement_are_exact() {
    let domains = TestDomains::new();
    let integer = (NumBigInt::from(1_u8) << 100_u32) + NumBigInt::from(3_u8);
    {
        let fault = PersistentMapFault::BeforeKernelMutation;
        let store = PersistentMapStore::new_hamt_dynamic(domains.vm.clone());
        let (key, key_probe) = domains.boxed_bigint(&integer);
        let (value, value_probe) = domains.boxed_float(-0.0);
        arm_fault(fault);
        assert_eq!(
            store
                .scope(&domains.vm)
                .unwrap()
                .put(key, value)
                .err()
                .unwrap(),
            PersistentMapRejection::fault_injected(fault)
        );
        assert!(store.is_empty());
        assert!(key_probe.upgrade().is_none());
        assert!(value_probe.upgrade().is_none());
    }

    let base = PersistentMapStore::from_hamt_pairs_last_wins(
        domains.vm.clone(),
        vec![(small(1), small(10)), (small(2), small(20))],
    )
    .unwrap();
    let (replacement, replacement_probe) = domains.boxed_bigint(&integer);
    arm_fault(PersistentMapFault::BeforeKernelMutation);
    assert_eq!(
        base.scope(&domains.vm)
            .unwrap()
            .put(small(1), replacement)
            .err()
            .unwrap(),
        PersistentMapRejection::fault_injected(PersistentMapFault::BeforeKernelMutation)
    );
    assert_small(
        base.scope(&domains.vm)
            .unwrap()
            .get(&small(1))
            .unwrap()
            .0
            .unwrap()
            .value(),
        10,
    );
    assert!(replacement_probe.upgrade().is_none());

    let (key, key_probe) = domains.boxed_bigint(&integer);
    let (value, value_probe) = domains.boxed_float(-0.0);
    let first = PersistentMapStore::new_hamt_dynamic(domains.vm.clone())
        .scope(&domains.vm)
        .unwrap()
        .put(key, value)
        .unwrap()
        .store;
    assert_eq!(first.observe().unwrap().fragment_backing_arc_edges, 2);
    let clone = first.clone();
    let second = first
        .scope(&domains.vm)
        .unwrap()
        .put(small(9), small(90))
        .unwrap()
        .store;
    drop(first);
    assert!(key_probe.upgrade().is_some());
    assert!(value_probe.upgrade().is_some());
    drop(clone);
    assert!(key_probe.upgrade().is_some());
    assert!(value_probe.upgrade().is_some());
    drop(second);
    assert!(key_probe.upgrade().is_none());
    assert!(value_probe.upgrade().is_none());
}

#[test]
fn persistent_map_nested_store_roots_drive_store_versions() {
    let domains = TestDomains::new();
    let make_chain = || {
        let key_leaf = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(small(2), small(20)), (small(1), small(10))],
        )
        .unwrap()
        .into_nested_root(&domains.vm)
        .unwrap();
        let value_leaf = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(small(1), small(10)), (small(2), small(20))],
        )
        .unwrap()
        .into_nested_root(&domains.vm)
        .unwrap();
        let middle = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(key_leaf, small(30)), (small(0), value_leaf)],
        )
        .unwrap()
        .into_nested_root(&domains.vm)
        .unwrap();
        let outer_value = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(small(1), small(10)), (small(2), small(20))],
        )
        .unwrap()
        .into_nested_root(&domains.vm)
        .unwrap();
        (middle, outer_value)
    };
    let (stored_key, stored_value) = make_chain();
    let base = PersistentMapStore::from_hamt_pairs_last_wins(
        domains.vm.clone(),
        vec![(stored_key, stored_value)],
    )
    .unwrap();
    let (query, query_value) = make_chain();
    let found = base
        .scope(&domains.vm)
        .unwrap()
        .get(&query)
        .unwrap()
        .0
        .unwrap();
    let mut workspace = PersistentSemanticWorkspace::default();
    assert_eq!(
        workspace.compare_roots(found.key(), &query).unwrap(),
        Ordering::Equal
    );
    assert_eq!(
        workspace
            .compare_roots(found.value(), &query_value)
            .unwrap(),
        Ordering::Equal
    );

    let (peer_key, peer_value) = make_chain();
    let peer = PersistentMapStore::from_hamt_pairs_last_wins(
        domains.vm.clone(),
        vec![(peer_key, peer_value)],
    )
    .unwrap();
    assert_eq!(
        base.scope(&domains.vm)
            .unwrap()
            .compare_store_exact(&peer)
            .unwrap()
            .0,
        Ordering::Equal
    );

    let replacement_value = PersistentMapStore::from_hamt_pairs_last_wins(
        domains.vm.clone(),
        vec![(small(1), small(11))],
    )
    .unwrap()
    .into_nested_root(&domains.vm)
    .unwrap();
    let replacement_key_probe = query.clone();
    let updated = base
        .scope(&domains.vm)
        .unwrap()
        .put(query, replacement_value)
        .unwrap()
        .store;
    let updated_entry = updated
        .scope(&domains.vm)
        .unwrap()
        .get(&replacement_key_probe)
        .unwrap()
        .0
        .unwrap();
    assert!(updated_entry.key().same_storage(&replacement_key_probe));
    assert_eq!(
        workspace
            .compare_roots(
                base.scope(&domains.vm)
                    .unwrap()
                    .get(&replacement_key_probe)
                    .unwrap()
                    .0
                    .unwrap()
                    .value(),
                &query_value,
            )
            .unwrap(),
        Ordering::Equal
    );

    let (materialized, report) = updated
        .scope(&domains.vm)
        .unwrap()
        .materialize_beam_key_order()
        .unwrap();
    assert_eq!(materialized.len(), 1);
    assert_eq!(report.retained_nested_store_root_edges, 2);
    assert!(report.transitive_nested_store_count >= 3);
    assert!(report.transitive_nested_entry_count >= 4);
    assert!(report.transitive_nested_known_payload_bytes > 0);

    let removed = updated
        .scope(&domains.vm)
        .unwrap()
        .remove(&replacement_key_probe)
        .unwrap();
    assert!(removed.store.is_empty());
    assert!(removed.removed.is_some());
    assert_eq!(base.len(), 1);
}

#[test]
fn persistent_map_nested_store_constructor_accepts_empty_and_returns_foreign_store() {
    let local = VmIdentityDomain::new();
    let foreign = VmIdentityDomain::new();
    let empty = PersistentMapStore::new_hamt_dynamic(local.clone())
        .into_nested_root(&local)
        .unwrap();
    let mut workspace = PersistentSemanticWorkspace::default();
    let peer = PersistentMapStore::new_hamt_dynamic(local.clone())
        .into_nested_root(&local)
        .unwrap();
    assert_eq!(
        workspace.compare_roots(&empty, &peer).unwrap(),
        Ordering::Equal
    );

    let store =
        PersistentMapStore::from_hamt_pairs_last_wins(local.clone(), vec![(small(1), small(10))])
            .unwrap();
    let before = store.observe().unwrap();
    let error = match store.into_nested_root(&foreign) {
        Ok(_) => panic!("foreign nested root construction must reject"),
        Err(error) => error,
    };
    let returned = error.into_store();
    assert_eq!(returned.observe().unwrap(), before);
    assert_eq!(returned.len(), 1);
    assert!(returned.into_nested_root(&local).is_ok());
}

#[test]
fn persistent_map_nested_store_census_dedupes_aliases_and_shared_hamt_allocations() {
    let domains = TestDomains::new();
    let alias = PersistentMapStore::from_hamt_pairs_last_wins(
        domains.vm.clone(),
        vec![(small(1), small(10))],
    )
    .unwrap()
    .into_nested_root(&domains.vm)
    .unwrap();
    let aliases = PersistentMapStore::from_hamt_pairs_last_wins(
        domains.vm.clone(),
        vec![(small(1), alias.clone()), (small(2), alias)],
    )
    .unwrap();
    let alias_observation = aliases.observe().unwrap();
    assert_eq!(alias_observation.store_count, 2);
    assert_eq!(alias_observation.nested_store_arc_edges, 2);
    assert_eq!(alias_observation.entry_allocations, 3);
    drop(aliases);

    let shared_payload = Arc::<[u8]>::from(vec![0x11; 65]);
    let first_storage = BinaryStorage::ordinary(Arc::clone(&shared_payload));
    let second_storage = BinaryStorage::ordinary(Arc::clone(&shared_payload));
    let (first_binary, first_probe) =
        domains.leased_binary(first_storage, ObjectKind::Binary, 520, 0);
    let (second_binary, second_probe) =
        domains.leased_binary(second_storage, ObjectKind::Binary, 520, 0);
    drop(shared_payload);
    let mut base_pairs = Vec::new();
    base_pairs.push((small(0), first_binary));
    base_pairs.extend((1_i64..64).map(|value| (small(value), small(value * 10))));
    let base =
        PersistentMapStore::from_hamt_pairs_last_wins(domains.vm.clone(), base_pairs).unwrap();
    let base_physical_event_visits = base.map.physical_events().count();
    let changed = base
        .scope(&domains.vm)
        .unwrap()
        .put(small(64), second_binary)
        .unwrap()
        .store;
    let changed_physical_event_visits = changed.map.physical_events().count();
    let base_root = base.into_nested_root(&domains.vm).unwrap();
    let changed_root = changed.into_nested_root(&domains.vm).unwrap();
    let outer = PersistentMapStore::from_hamt_pairs_last_wins(
        domains.vm.clone(),
        vec![(small(1), base_root), (small(2), changed_root)],
    )
    .unwrap();
    let outer_physical_event_visits = outer.map.physical_events().count();
    let census = outer.observe().unwrap();
    assert_eq!(census.store_count, 3);
    assert_eq!(census.nested_store_arc_edges, 2);
    assert_eq!(census.unique_fragment_backings, 2);
    assert_eq!(census.entries, 131);
    assert_eq!(census.entry_allocations, 67);
    assert!(census.skipped_hamt_containers > 0);
    assert!(
        census.physical_event_visits
            < base_physical_event_visits
                + changed_physical_event_visits
                + outer_physical_event_visits,
        "shared HAMT containers must be skipped rather than retraversed"
    );
    assert_eq!(census.binary_lease_count, 2);
    assert_eq!(
        census.binary_lease_retained_words,
        (65 / size_of::<u64>()) * 2
    );
    assert_eq!(census.physical_event_walker_inline_bytes, 2_448);
    assert_eq!(
        census.census_control_inline_bytes,
        size_of::<HashSet<PersistentNestedStoreIdentity>>()
            + size_of::<HashSet<super::super::UniqueFragmentIdentity>>()
            + size_of::<HashSet<OtpHamtAllocationIdentity>>()
            + size_of::<Vec<&'static PersistentMapStore>>()
    );
    let expected_payload = payload_bytes(
        census.transient_store_identity_capacity,
        size_of::<PersistentNestedStoreIdentity>(),
    )
    .unwrap()
    .checked_add(
        payload_bytes(
            census.transient_fragment_identity_capacity,
            size_of::<super::super::UniqueFragmentIdentity>(),
        )
        .unwrap(),
    )
    .and_then(|bytes| {
        bytes.checked_add(
            payload_bytes(
                census.transient_hamt_identity_capacity,
                size_of::<OtpHamtAllocationIdentity>(),
            )
            .ok()?,
        )
    })
    .and_then(|bytes| {
        bytes.checked_add(
            payload_bytes(
                census.transient_store_worklist_capacity,
                size_of::<&PersistentMapStore>(),
            )
            .ok()?,
        )
    })
    .unwrap();
    assert_eq!(census.transient_known_payload_bytes, expected_payload);
    assert_eq!(census.hash_table_bucket_bytes, None);
    assert_eq!(census.allocator_header_bytes, None);
    drop(outer);
    assert!(first_probe.upgrade().is_none());
    assert!(second_probe.upgrade().is_none());
}

#[test]
fn persistent_map_census_dedupes_shared_collision_sequence_nodes() {
    let vm = VmIdentityDomain::new();
    let base = forced_collision_store(
        &vm,
        (0..257)
            .map(|key| (small(key), small(1_000 + key)))
            .collect(),
    );
    let mut workspace = PersistentSemanticWorkspace::default();
    let mutation = base
        .map
        .insert(
            MapKeyHash64::from_raw(37),
            small(128),
            small(9_128),
            InsertPolicy::Put,
            &PersistentSemantics,
            &mut workspace,
            &PersistentValueIdentity,
        )
        .unwrap();
    assert!(!mutation.inserted);
    assert!(mutation.previous.is_some());
    let changed = PersistentMapStore {
        vm: vm.clone(),
        order_lineage: raw_hamt_order_lineage(),
        map: mutation.map,
    };
    let base_root = base.clone().into_nested_root(&vm).unwrap();
    let changed_root = changed.clone().into_nested_root(&vm).unwrap();
    let outer = PersistentMapStore::from_hamt_pairs_last_wins(
        vm.clone(),
        vec![(small(1), base_root), (small(2), changed_root)],
    )
    .unwrap();

    let mut seen = HashSet::new();
    let mut expected_nodes = 0_usize;
    let mut expected_slices = 0_usize;
    let mut expected_entries = 0_usize;
    let mut expected_node_bytes = 0_usize;
    let mut expected_child_bytes = 0_usize;
    let mut expected_collision_bytes = 0_usize;
    let mut expected_edges = 0_usize;
    let mut expected_visits = 0_usize;
    let mut expected_skips = 0_usize;
    let mut saw_collision_leaf = false;
    let mut saw_collision_branch = false;
    for map in [&outer.map, &base.map, &changed.map] {
        let mut events = map.physical_events();
        while let Some(event) = events.next() {
            expected_visits += 1;
            let identity = event.allocation_identity();
            match event {
                OtpHamtPhysicalEvent::HeadBitmapStart {
                    child_count,
                    child_bytes,
                    node_bytes,
                    ..
                }
                | OtpHamtPhysicalEvent::HeadArray16Start {
                    child_count,
                    child_bytes,
                    node_bytes,
                    ..
                } => {
                    expected_edges += 1;
                    if seen.insert(identity.unwrap()) {
                        expected_nodes += 1;
                        expected_slices += 1;
                        expected_node_bytes += node_bytes;
                        expected_child_bytes += child_bytes;
                        expected_edges += child_count;
                    } else {
                        expected_skips += 1;
                        events.skip_current_container();
                    }
                }
                OtpHamtPhysicalEvent::BitmapStart {
                    child_count,
                    child_bytes,
                    node_bytes,
                    ..
                } => {
                    if seen.insert(identity.unwrap()) {
                        expected_nodes += 1;
                        expected_slices += 1;
                        expected_node_bytes += node_bytes;
                        expected_child_bytes += child_bytes;
                        expected_edges += child_count;
                    } else {
                        expected_skips += 1;
                        events.skip_current_container();
                    }
                }
                OtpHamtPhysicalEvent::CollisionStart { node_bytes, .. } => {
                    if seen.insert(identity.unwrap()) {
                        expected_nodes += 1;
                        expected_node_bytes += node_bytes;
                        expected_edges += 1;
                    } else {
                        expected_skips += 1;
                        events.skip_current_container();
                    }
                }
                OtpHamtPhysicalEvent::CollisionSequenceLeafStart {
                    entry_count,
                    entry_bytes,
                    node_bytes,
                    ..
                } => {
                    saw_collision_leaf = true;
                    if seen.insert(identity.unwrap()) {
                        expected_nodes += 1;
                        expected_slices += 1;
                        expected_node_bytes += node_bytes;
                        expected_collision_bytes += entry_bytes;
                        expected_edges += entry_count;
                    } else {
                        expected_skips += 1;
                        events.skip_current_container();
                    }
                }
                OtpHamtPhysicalEvent::CollisionSequenceBranchStart {
                    child_count,
                    child_bytes,
                    node_bytes,
                    ..
                } => {
                    saw_collision_branch = true;
                    if seen.insert(identity.unwrap()) {
                        expected_nodes += 1;
                        expected_slices += 1;
                        expected_node_bytes += node_bytes;
                        expected_child_bytes += child_bytes;
                        expected_edges += child_count;
                    } else {
                        expected_skips += 1;
                        events.skip_current_container();
                    }
                }
                OtpHamtPhysicalEvent::Entry(_) => {
                    if seen.insert(identity.unwrap()) {
                        expected_entries += 1;
                    }
                }
                OtpHamtPhysicalEvent::Empty
                | OtpHamtPhysicalEvent::HeadEnd
                | OtpHamtPhysicalEvent::BitmapEnd
                | OtpHamtPhysicalEvent::CollisionEnd
                | OtpHamtPhysicalEvent::CollisionSequenceEnd => {}
            }
        }
    }
    assert!(saw_collision_leaf);
    assert!(saw_collision_branch);
    assert!(expected_skips > 0);

    let census = outer.observe().unwrap();
    assert_eq!(census.node_allocations, expected_nodes);
    assert_eq!(census.node_slice_allocations, expected_slices);
    assert_eq!(census.entry_allocations, expected_entries);
    assert_eq!(census.node_inline_bytes, expected_node_bytes);
    assert_eq!(census.child_slice_bytes, expected_child_bytes);
    assert_eq!(census.collision_slice_bytes, expected_collision_bytes);
    assert_eq!(census.hamt_arc_edges, expected_edges);
    assert_eq!(census.physical_event_visits, expected_visits);
    assert_eq!(census.skipped_hamt_containers, expected_skips);
}

#[test]
fn persistent_map_nested_store_miri_fault_census_and_retirement_matrix() {
    let domains = TestDomains::new();
    let drops = Arc::new(AtomicUsize::new(0));
    let resource = counted_resource(Arc::clone(&drops));
    let (leaf, leaf_probe) = domains.resource(resource.clone());
    let stored_key = PersistentMapStore::from_hamt_pairs_last_wins(
        domains.vm.clone(),
        vec![(small(1), leaf), (small(2), small(20))],
    )
    .unwrap()
    .into_nested_root(&domains.vm)
    .unwrap();
    let store = PersistentMapStore::from_hamt_pairs_last_wins(
        domains.vm.clone(),
        vec![(stored_key, small(90))],
    )
    .unwrap();
    let (query_leaf, query_probe) = domains.resource(resource.clone());
    let query = PersistentMapStore::from_hamt_pairs_last_wins(
        domains.vm.clone(),
        vec![(small(1), query_leaf), (small(2), small(20))],
    )
    .unwrap()
    .into_nested_root(&domains.vm)
    .unwrap();
    let (mutation_leaf, mutation_key_probe) = domains.resource(resource.clone());
    let mutation_key = PersistentMapStore::from_hamt_pairs_last_wins(
        domains.vm.clone(),
        vec![(small(1), mutation_leaf), (small(2), small(20))],
    )
    .unwrap()
    .into_nested_root(&domains.vm)
    .unwrap();
    let mutation_key_identity = mutation_key
        .nested_store_edge()
        .expect("mutation key is a nested Store")
        .identity();
    let (candidate_leaf, candidate_probe) = domains.tuple_of_smalls(&[7, 8, 9]);
    let candidate = PersistentMapStore::from_hamt_pairs_last_wins(
        domains.vm.clone(),
        vec![(small(7), candidate_leaf)],
    )
    .unwrap()
    .into_nested_root(&domains.vm)
    .unwrap();
    let candidate_identity = candidate
        .nested_store_edge()
        .expect("mutation value is a nested Store")
        .identity();
    drop(resource);
    let before = store.observe().unwrap();
    let baseline_census = store.observe().unwrap();
    assert!(baseline_census.transient_reserve_attempts > 0);

    for ordinal in 0..baseline_census.transient_reserve_attempts {
        let fault = PersistentMapFault::BeforeTransitiveCensusReserve { ordinal };
        arm_fault(fault);
        assert_eq!(
            store.observe().unwrap_err(),
            PersistentMapRejection::fault_injected(fault)
        );
        assert_eq!(store.observe().unwrap(), before);
        assert!(leaf_probe.upgrade().is_some());
        assert!(query_probe.upgrade().is_some());
    }

    arm_semantic_reserve_fault(usize::MAX);
    assert!(
        store
            .scope(&domains.vm)
            .unwrap()
            .get(&query)
            .unwrap()
            .0
            .is_some()
    );
    let (still_armed, semantic_attempts) = clear_semantic_reserve_fault();
    assert!(still_armed);
    assert!(semantic_attempts > 0);
    for ordinal in 0..semantic_attempts {
        arm_semantic_reserve_fault(ordinal);
        assert!(matches!(
            store.scope(&domains.vm).unwrap().get(&query),
            Err(PersistentMapRejection::Storage { .. })
        ));
        assert!(!clear_semantic_reserve_fault().0);
        assert_eq!(store.observe().unwrap(), before);
        assert!(leaf_probe.upgrade().is_some());
        assert!(query_probe.upgrade().is_some());
    }

    arm_fault(PersistentMapFault::BeforeKernelMutation);
    let error = store
        .scope(&domains.vm)
        .unwrap()
        .put(mutation_key, candidate)
        .err()
        .expect("faulted nested mutation must return its roots");
    let (cause, returned_key, returned_value) = error.into_parts();
    assert_eq!(
        cause,
        PersistentMapRejection::fault_injected(PersistentMapFault::BeforeKernelMutation)
    );
    assert_eq!(store.observe().unwrap(), before);
    assert!(
        returned_key
            .nested_store_edge()
            .expect("returned mutation key stays nested")
            .identity()
            == mutation_key_identity
    );
    assert!(
        returned_value
            .nested_store_edge()
            .expect("returned mutation value stays nested")
            .identity()
            == candidate_identity
    );
    assert!(mutation_key_probe.upgrade().is_some());
    assert!(candidate_probe.upgrade().is_some());
    drop((returned_key, returned_value));
    assert!(mutation_key_probe.upgrade().is_none());
    assert!(candidate_probe.upgrade().is_none());
    assert_eq!(store.observe().unwrap(), before);

    assert!(
        store
            .scope(&domains.vm)
            .unwrap()
            .get(&query)
            .unwrap()
            .0
            .is_some()
    );
    drop((query, store));
    assert!(leaf_probe.upgrade().is_none());
    assert!(query_probe.upgrade().is_none());
    assert_eq!(drops.load(AtomicOrdering::Relaxed), 1);
}

#[test]
fn persistent_map_nested_store_terminal_is_stack_bounded_and_dag_safe() {
    const DEPTH: usize = 10_000;

    let domains = TestDomains::new();
    let integer = (NumBigInt::from(1_u8) << 100_u32) + NumBigInt::from(91_u8);
    let (leaf, leaf_probe) = domains.boxed_bigint(&integer);
    let mut chain = terminal_store_with_value(&domains.vm, leaf);
    for _ in 0..DEPTH {
        let nested = chain.into_nested_root(&domains.vm).unwrap();
        chain = terminal_store_with_value(&domains.vm, nested);
    }
    std::thread::Builder::new()
        .name("persistent-map-nested-terminal".into())
        .stack_size(64 * 1024)
        .spawn(move || drop(chain))
        .unwrap()
        .join()
        .unwrap();
    assert!(leaf_probe.upgrade().is_none());

    let drops = Arc::new(AtomicUsize::new(0));
    let resource = counted_resource(Arc::clone(&drops));
    let (leaf, probe) = domains.resource(resource.clone());
    let nested = terminal_store_with_value(&domains.vm, leaf)
        .into_nested_root(&domains.vm)
        .unwrap();
    let shared = PersistentMapStore::from_hamt_pairs_last_wins(
        domains.vm.clone(),
        vec![(small(1), nested.clone()), (small(2), nested)],
    )
    .unwrap();
    let old = shared.clone();
    let new = shared
        .scope(&domains.vm)
        .unwrap()
        .put(small(3), small(30))
        .unwrap()
        .store;
    drop(resource);
    drop(shared);
    assert!(probe.upgrade().is_some());
    drop(old);
    assert!(probe.upgrade().is_some());
    drop(new);
    assert!(probe.upgrade().is_none());
    assert_eq!(drops.load(AtomicOrdering::Relaxed), 1);
}

#[test]
fn persistent_map_nested_store_semantics_are_stack_bounded_at_ten_thousand_maps() {
    const DEPTH: usize = 10_000;

    let domains = TestDomains::new();
    let mut left = terminal_store_with_sorted_pair(&domains.vm, small(91));
    let mut right = terminal_store_with_sorted_pair(&domains.vm, small(91));
    for _ in 0..DEPTH {
        left = terminal_store_with_sorted_pair(
            &domains.vm,
            left.into_nested_root(&domains.vm).unwrap(),
        );
        right = terminal_store_with_sorted_pair(
            &domains.vm,
            right.into_nested_root(&domains.vm).unwrap(),
        );
    }
    let vm = domains.vm.clone();
    std::thread::Builder::new()
        .name("persistent-map-nested-semantics".into())
        .stack_size(64 * 1024)
        .spawn(move || {
            let left = left.into_nested_root(&vm).unwrap();
            let right = right.into_nested_root(&vm).unwrap();
            let mut workspace = PersistentSemanticWorkspace::default();
            let left_hash = workspace.hash_root(&FixedMapKeyState, &left).unwrap();
            let right_hash = workspace.hash_root(&FixedMapKeyState, &right).unwrap();
            assert_eq!(left_hash, right_hash);
            assert_eq!(
                workspace.compare_roots(&left, &right).unwrap(),
                Ordering::Equal
            );
            let work = workspace.work();
            assert!(
                work.exact_comparisons >= u64::try_from(DEPTH).unwrap(),
                "every two-entry nested map must enter the iterative key sort"
            );
            assert!(work.nested_store_edge_capacity >= u64::try_from(DEPTH).unwrap());
            assert!(work.nested_entry_checkpoint_capacity >= u64::try_from(DEPTH * 2).unwrap());
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn lexical_atom_map_scalar_is_bounded_and_distinguishes_value_families() {
    enum ScalarValue {
        Atom(Atom),
        Small(i64),
        Other,
    }

    struct AtomMapSource {
        rows: Vec<(Atom, ScalarValue)>,
    }

    impl ExactMapKeySemanticSource for AtomMapSource {
        type Object = ();

        fn root_value(&self) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
            Ok(SemanticValue::Object(()))
        }

        fn object_header(
            &self,
            (): Self::Object,
        ) -> Result<SemanticObjectHeader<'_>, PersistentMapRejection> {
            Ok(SemanticObjectHeader::Map {
                pair_count: self.rows.len(),
                field_count: self.rows.len() * 2,
            })
        }

        fn native_record_field_name(
            &self,
            (): Self::Object,
            _index: usize,
        ) -> Result<&str, PersistentMapRejection> {
            Err(PersistentMapRejection::InvalidFragmentProjection)
        }

        fn object_field_value(
            &self,
            (): Self::Object,
            index: usize,
        ) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
            if index < self.rows.len() {
                return Ok(SemanticValue::Scalar(SemanticScalar::Atom(
                    SemanticAtom::from_str(self.rows[index].0.as_str()),
                )));
            }
            match &self.rows[index - self.rows.len()].1 {
                ScalarValue::Atom(value) => Ok(SemanticValue::Scalar(SemanticScalar::Atom(
                    SemanticAtom::from_str(value.as_str()),
                ))),
                ScalarValue::Small(value) => Ok(SemanticValue::Scalar(SemanticScalar::Small(
                    CanonicalSmall::new(*value)?,
                ))),
                ScalarValue::Other => Ok(SemanticValue::Scalar(SemanticScalar::Nil)),
            }
        }
    }

    let source = AtomMapSource {
        rows: vec![
            (
                Atom::known("name_domain"),
                ScalarValue::Atom(Atom::known("shortnames")),
            ),
            (Atom::known("net_ticktime"), ScalarValue::Small(11)),
            (Atom::known("hidden"), ScalarValue::Other),
        ],
    };
    assert_eq!(
        lexical_atom_map_scalar(&source, "name_domain", 3).unwrap(),
        Some((Some(Atom::known("shortnames")), None))
    );
    assert_eq!(
        lexical_atom_map_scalar(&source, "net_ticktime", 3).unwrap(),
        Some((None, Some(11)))
    );
    assert_eq!(
        lexical_atom_map_scalar(&source, "hidden", 3).unwrap(),
        Some((None, None))
    );
    assert_eq!(
        lexical_atom_map_scalar(&source, "missing", 3).unwrap(),
        None
    );
    assert_eq!(
        lexical_atom_map_scalar(&source, "name_domain", 2).unwrap(),
        None
    );
}

#[test]
fn persistent_map_nested_store_concurrent_final_edges_retire_once() {
    let domains = TestDomains::new();
    let drops = Arc::new(AtomicUsize::new(0));
    let resource = counted_resource(Arc::clone(&drops));
    let (leaf, probe) = domains.resource(resource.clone());
    let nested = terminal_store_with_value(&domains.vm, leaf)
        .into_nested_root(&domains.vm)
        .unwrap();
    let left = terminal_store_with_value(&domains.vm, nested.clone());
    let right = terminal_store_with_value(&domains.vm, nested);
    drop(resource);

    let barrier = Arc::new(Barrier::new(3));
    let left_barrier = Arc::clone(&barrier);
    let left = std::thread::spawn(move || {
        left_barrier.wait();
        drop(left);
    });
    let right_barrier = Arc::clone(&barrier);
    let right = std::thread::spawn(move || {
        right_barrier.wait();
        drop(right);
    });
    barrier.wait();
    left.join().unwrap();
    right.join().unwrap();
    assert!(probe.upgrade().is_none());
    assert_eq!(drops.load(AtomicOrdering::Relaxed), 1);
}

#[test]
fn persistent_map_fragment_fun_chain_is_iterative_on_small_stack() {
    const DEPTH: usize = 10_000;
    let domains = TestDomains::new();
    let (left, left_probe) = domains.nested_fun_chain(DEPTH);
    let (right, right_probe) = domains.nested_fun_chain(DEPTH);
    std::thread::Builder::new()
        .name("persistent-map-fragment-fun-semantics".into())
        .stack_size(128 * 1024)
        .spawn(move || {
            let mut workspace = PersistentSemanticWorkspace::default();
            let left_hash = workspace.hash_root(&FixedMapKeyState, &left).unwrap();
            let right_hash = workspace.hash_root(&FixedMapKeyState, &right).unwrap();
            assert_eq!(left_hash, right_hash);
            assert_eq!(
                workspace.compare_roots(&left, &right).unwrap(),
                Ordering::Equal
            );
            let work = workspace.work();
            assert!(work.object_visits >= u64::try_from(DEPTH).unwrap());
            assert!(work.field_visits >= u64::try_from(DEPTH).unwrap());
        })
        .unwrap()
        .join()
        .unwrap();
    assert!(left_probe.upgrade().is_none());
    assert!(right_probe.upgrade().is_none());
}

#[test]
fn persistent_map_fragment_maps_match_direct_nested_store() {
    let domains = TestDomains::new();
    for pairs in [
        Vec::<(i64, i64)>::new(),
        vec![(1, 10)],
        (0..40_i64).rev().map(|key| (key, key * 10)).collect(),
    ] {
        let (fragment, probe) = domains.flat_map_of_small_pairs(&pairs);
        let direct = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            pairs
                .iter()
                .map(|(key, value)| (small(*key), small(*value)))
                .collect(),
        )
        .unwrap()
        .into_nested_root(&domains.vm)
        .unwrap();
        let mut workspace = PersistentSemanticWorkspace::default();
        assert_eq!(
            workspace.hash_root(&FixedMapKeyState, &fragment).unwrap(),
            workspace.hash_root(&FixedMapKeyState, &direct).unwrap()
        );
        assert_eq!(
            workspace.compare_roots(&fragment, &direct).unwrap(),
            Ordering::Equal
        );
        drop(fragment);
        drop(direct);
        assert!(probe.upgrade().is_none());
    }

    let ordering_cases = [
        (vec![(1, 10)], vec![(1, 10), (2, 20)]),
        (vec![(3, 0), (1, 9)], vec![(2, 9), (1, 0)]),
        (vec![(2, 0), (1, 5)], vec![(1, 0), (2, 9)]),
        (
            (0..32_i64).rev().map(|key| (key, key * 10)).collect(),
            (0..33_i64).map(|key| (key, key * 10)).collect(),
        ),
    ];
    for (left_pairs, right_pairs) in ordering_cases {
        let (left, left_probe) = domains.flat_map_of_small_pairs(&left_pairs);
        let (right, right_probe) = domains.flat_map_of_small_pairs(&right_pairs);
        let left_direct = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            left_pairs
                .iter()
                .map(|(key, value)| (small(*key), small(*value)))
                .collect(),
        )
        .unwrap()
        .into_nested_root(&domains.vm)
        .unwrap();
        let right_direct = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            right_pairs
                .iter()
                .map(|(key, value)| (small(*key), small(*value)))
                .collect(),
        )
        .unwrap()
        .into_nested_root(&domains.vm)
        .unwrap();
        let mut workspace = PersistentSemanticWorkspace::default();
        let expected = workspace
            .compare_roots(&left_direct, &right_direct)
            .unwrap();
        assert_eq!(workspace.compare_roots(&left, &right).unwrap(), expected);
        assert_eq!(
            workspace.compare_roots(&right, &left).unwrap(),
            expected.reverse()
        );
        assert_eq!(
            workspace.compare_roots(&left, &right_direct).unwrap(),
            expected
        );
        assert_eq!(
            workspace.compare_roots(&right_direct, &left).unwrap(),
            expected.reverse()
        );
        assert_eq!(
            workspace.compare_roots(&left_direct, &right).unwrap(),
            expected
        );
        assert_eq!(
            workspace.compare_roots(&right, &left_direct).unwrap(),
            expected.reverse()
        );
        drop((left, right, left_direct, right_direct));
        assert!(left_probe.upgrade().is_none());
        assert!(right_probe.upgrade().is_none());
    }

    let (fragment, fragment_probe) = domains.flat_map_of_small_pairs(&[(2, 20), (1, 10)]);
    let direct = PersistentMapStore::from_hamt_pairs_last_wins(
        domains.vm.clone(),
        vec![(small(1), small(10)), (small(2), small(20))],
    )
    .unwrap()
    .into_nested_root(&domains.vm)
    .unwrap();
    let mut workspace = PersistentSemanticWorkspace::default();
    assert_eq!(
        workspace.hash_root(&FixedMapKeyState, &fragment).unwrap(),
        workspace.hash_root(&FixedMapKeyState, &direct).unwrap()
    );
    assert_eq!(
        workspace.compare_roots(&fragment, &direct).unwrap(),
        Ordering::Equal
    );

    let store = PersistentMapStore::from_hamt_pairs_last_wins(
        domains.vm.clone(),
        vec![(fragment, small(77))],
    )
    .unwrap();
    let (found, _) = store.scope(&domains.vm).unwrap().get(&direct).unwrap();
    assert_eq!(
        workspace
            .compare_roots(found.unwrap().value(), &small(77))
            .unwrap(),
        Ordering::Equal
    );
    drop(store);
    drop(direct);
    assert!(fragment_probe.upgrade().is_none());

    let (duplicate, duplicate_probe) = domains.hamt_map_of_small_pairs(&[(1, 10), (1, 20)]);
    let error = match PersistentMapStore::from_hamt_pairs_last_wins(
        domains.vm.clone(),
        vec![(duplicate, small(1))],
    ) {
        Ok(_) => panic!("duplicate Fragment map keys must reject"),
        Err(error) => error,
    };
    let (cause, pairs) = error.into_parts();
    assert_eq!(cause, PersistentMapRejection::DuplicateKey);
    drop(pairs);
    assert!(duplicate_probe.upgrade().is_none());
}

#[test]
fn large_raw_flat_map_nested_in_tuple_keeps_canonical_key_route() {
    let domains = TestDomains::new();
    let ordered = (0..40_i64).map(|key| (key, key * 10)).collect::<Vec<_>>();
    let reversed = ordered.iter().copied().rev().collect::<Vec<_>>();
    let (stored, stored_probe) =
        domains.compound_with_flat_map(FragmentObjectShape::Tuple, &reversed);
    let (query, query_probe) = domains.compound_with_flat_map(FragmentObjectShape::Tuple, &ordered);
    let mut workspace = PersistentSemanticWorkspace::default();
    assert_eq!(
        workspace.compare_roots(&stored, &query).unwrap(),
        Ordering::Equal
    );
    assert_eq!(
        workspace.hash_root(&FixedMapKeyState, &stored).unwrap(),
        workspace.hash_root(&FixedMapKeyState, &query).unwrap()
    );
    let store = PersistentMapStore::from_hamt_pairs_last_wins(
        domains.vm.clone(),
        vec![(stored, small(91))],
    )
    .unwrap();
    assert_small(
        store
            .scope(&domains.vm)
            .unwrap()
            .get(&query)
            .unwrap()
            .0
            .unwrap()
            .value(),
        91,
    );
    drop((query, store));
    assert!(stored_probe.upgrade().is_none());
    assert!(query_probe.upgrade().is_none());
}

#[test]
fn prepared_raw_flat_hamt_store_shares_the_operation_payload_budget() {
    let domains = TestDomains::new();
    let pairs = (0..40_i64).map(|key| (key, key * 10)).collect::<Vec<_>>();
    let (root, probe) = domains.compound_with_flat_map(FragmentObjectShape::Tuple, &pairs);
    let retained_root = root.clone();
    let build_bound =
        OtpHamtMap::<PersistentRoot, PersistentRoot>::preplanned_build_payload_bound(pairs.len())
            .unwrap();
    assert!(build_bound < MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES);

    let mut limited =
        PreparedSemanticOperation::with_limit(PersistentSemanticWorkspace::default(), build_bound);
    let error = limited
        .prepared
        .prepare_nested_maps(&[&root], Some(&limited.budget));
    assert!(matches!(
        &error,
        Err(PersistentMapRejection::SemanticWorkspaceLimit { limit: Some(limit) })
            if limit.required_known_payload_bytes > build_bound
                && limit.configured_known_payload_bytes == build_bound
    ));
    assert!(root.same_storage(&retained_root));
    drop(limited);

    let mut admitted = PreparedSemanticOperation::with_limit(
        PersistentSemanticWorkspace::default(),
        MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES,
    );
    admitted
        .prepared
        .prepare_nested_maps(&[&root], Some(&admitted.budget))
        .unwrap();
    let created = admitted.prepared.prepared_fragment_store_payload_bytes;
    assert!(created > size_of::<PersistentMapStore>());
    let derived = admitted
        .prepared
        .fragment_map_store_overrides
        .values()
        .map(|&index| admitted.prepared.nested_stores[index].store())
        .next()
        .expect("large raw Flat map receives one derived Store");
    assert_eq!(created, prepared_hamt_store_payload(&derived.map).unwrap());
    assert!(admitted.budget.live_known_payload_bytes.get() >= created);
    assert!(
        admitted
            .prepared
            .bulk_latched_known_payload_bytes()
            .unwrap()
            >= created
    );
    admitted.prepared.finish_nested_operation().unwrap();
    assert!(
        admitted.prepared.work().scratch_peak_known_payload_bytes >= build_bound as u64,
        "the reported preparation peak includes the admitted build bound"
    );
    drop(admitted);

    let mut workspace = PersistentSemanticWorkspace::default();
    assert_eq!(
        workspace.hash_root(&FixedMapKeyState, &root).unwrap(),
        workspace
            .hash_root(&FixedMapKeyState, &retained_root)
            .unwrap()
    );
    drop((workspace, root, retained_root));
    assert!(probe.upgrade().is_none());
}

#[test]
fn prepared_store_bulk_comparisons_release_discarded_fragment_plans() {
    let domains = TestDomains::new();
    let (left, left_probe) =
        domains.compound_with_flat_map(FragmentObjectShape::Tuple, &[(1, 10), (2, 20)]);
    let (right, right_probe) =
        domains.compound_with_flat_map(FragmentObjectShape::Tuple, &[(2, 20), (1, 10)]);
    let (plain, plain_probe) = domains.tuple_of_smalls(&[1, 2, 3]);
    let budget = SemanticWorkspaceBudget::new(MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES);
    let semantics = PreparedFragmentStoreSemantics {
        budget: Some(&budget),
    };
    let mut workspace = PersistentSemanticWorkspace {
        prepare_fragment_routes: false,
        ..PersistentSemanticWorkspace::default()
    };
    assert_eq!(
        semantics.compare(&left, &right, &mut workspace).unwrap(),
        Ordering::Equal
    );
    assert!(semantics.strict_eq(&left, &right, &mut workspace).unwrap());
    assert!(semantics.strict_eq(&plain, &plain, &mut workspace).unwrap());
    let retained = budget.live_known_payload_bytes.get();
    let admitted_peak = budget.peak_known_payload_bytes.get();
    assert!(retained > 0);
    assert!(admitted_peak >= retained);
    assert_eq!(workspace.fragment_schedule_report_totals.0, 0);

    for _ in 0..32 {
        assert_eq!(
            semantics.compare(&left, &right, &mut workspace).unwrap(),
            Ordering::Equal
        );
        assert!(semantics.strict_eq(&left, &right, &mut workspace).unwrap());
        assert!(semantics.strict_eq(&plain, &plain, &mut workspace).unwrap());
        assert_eq!(budget.live_known_payload_bytes.get(), retained);
        assert_eq!(workspace.fragment_schedule_report_totals.0, 0);
    }
    assert_eq!(budget.peak_known_payload_bytes.get(), admitted_peak);
    drop((semantics, workspace, left, right, plain));
    assert!(left_probe.upgrade().is_none());
    assert!(right_probe.upgrade().is_none());
    assert!(plain_probe.upgrade().is_none());
}

fn assert_fragment_schedule_report_totals(workspace: &PersistentSemanticWorkspace) {
    let reports = workspace
        .fragment_schedules
        .iter()
        .fold((0_u64, 0_u64), |totals, schedule| {
            (
                totals
                    .0
                    .checked_add(schedule.report.retained_known_payload_bytes)
                    .unwrap(),
                totals
                    .1
                    .checked_add(schedule.report.retained_known_allocations)
                    .unwrap(),
            )
        });
    assert_eq!(workspace.fragment_schedule_report_totals, reports);
    assert_eq!(
        workspace.fragment_schedule_retained_totals().unwrap(),
        (
            reports.0
                + payload_bytes(
                    workspace.fragment_schedules.capacity(),
                    size_of::<CanonicalFragmentMapSchedule>()
                )
                .unwrap()
                + payload_bytes(
                    workspace.fragment_schedule_indices.capacity(),
                    size_of::<(UniqueFragmentIdentity, Option<usize>)>()
                )
                .unwrap(),
            reports.1
                + u64::from(workspace.fragment_schedules.capacity() != 0)
                + u64::from(workspace.fragment_schedule_indices.capacity() != 0),
        )
    );
}

fn run_fragment_forest_totals_consumer(roles: usize, shared: bool) -> u64 {
    let domains = TestDomains::new();
    let (source, source_probe) = domains.flat_map_of_small_pairs(&[(1, 10), (2, 20)]);
    let PersistentMapPairRoot::Fragment(source) = source.into_map_pair_root() else {
        unreachable!()
    };
    let mut probes = Vec::new();
    let roots = (0..roles)
        .map(|_| {
            if shared {
                PersistentRoot::from_owned_semantic_fragment(source.clone())
            } else {
                let (root, probe) = domains.flat_map_of_small_pairs(&[(1, 10), (2, 20)]);
                probes.push(probe);
                root
            }
        })
        .collect();
    let budget = SemanticWorkspaceBudget::new(usize::MAX);
    let forest =
        PersistentSemanticForest::finish_roots(roots, None, false, &budget, budget.scratch())
            .unwrap();
    assert_eq!(forest.fragment_edges.len(), if shared { 1 } else { roles });
    let first = forest.root(0).unwrap();
    let second = forest.root(roles - 1).unwrap();
    let mut digest = None;
    for _ in 0..2 {
        let hash = exact_semantic_hash_using_budget(&FixedMapKeyState, &first, &budget)
            .unwrap()
            .0;
        assert_eq!(*digest.get_or_insert(hash), hash);
        assert!(
            semantic_kernel::semantic_equal_using_budget(
                &first,
                &second,
                SemanticEquality::Exact,
                &budget
            )
            .unwrap()
            .0
        );
    }
    assert!(budget.peak_known_payload_bytes.get() >= budget.live_known_payload_bytes.get());
    drop(forest);
    drop(source);
    assert!(source_probe.upgrade().is_none());
    assert!(probes.iter().all(|probe| probe.upgrade().is_none()));
    digest.unwrap()
}

#[test]
fn fragment_forest_totals_preserve_complete_distinct_and_shared_operations() {
    for roles in [1, 3, 32, 1024] {
        assert_eq!(
            run_fragment_forest_totals_consumer(roles, false),
            run_fragment_forest_totals_consumer(roles, true)
        );
    }
}

#[test]
#[ignore = "fixed complete-operation receiver forest measurement"]
fn fragment_forest_totals_fixed_work() {
    let read_count = |name: &str, default: usize, maximum: usize| {
        let count = match std::env::var(name) {
            Ok(value) => value
                .parse::<usize>()
                .expect("forest counts must be unsigned integers"),
            Err(std::env::VarError::NotPresent) => default,
            Err(error) => panic!("invalid {name}: {error}"),
        };
        assert!(
            (1..=maximum).contains(&count),
            "{name} must be in 1..={maximum}"
        );
        count
    };
    let roles = read_count("DREAM_FOREST_ROLES", 1024, 1024);
    let repetitions = read_count("DREAM_FOREST_REPETITIONS", 1, 1000);
    let shared = match std::env::var("DREAM_FOREST_SHARED") {
        Ok(value) if value == "0" => false,
        Ok(value) if value == "1" => true,
        Err(std::env::VarError::NotPresent) => false,
        _ => panic!("DREAM_FOREST_SHARED must be 0 or 1"),
    };
    // Derive the expected hash from the known map fixture independently of
    // receiver-forest construction, then check every complete operation.
    let domains = TestDomains::new();
    let (known_root, probe) = domains.flat_map_of_small_pairs(&[(1, 10), (2, 20)]);
    let expected_hash = PersistentSemanticWorkspace::default()
        .hash_root(&FixedMapKeyState, &known_root)
        .unwrap();
    drop(known_root);
    assert!(probe.upgrade().is_none());
    let mut digest = 0_u64;
    let mut expected_digest = 0_u64;
    for repetition in 0..repetitions {
        let hash = run_fragment_forest_totals_consumer(roles, shared);
        assert_eq!(hash, expected_hash);
        digest = digest
            .wrapping_mul(0x100_0000_01b3)
            .wrapping_add(hash)
            .wrapping_add(repetition as u64 + 1);
        expected_digest = expected_digest
            .wrapping_mul(0x100_0000_01b3)
            .wrapping_add(expected_hash)
            .wrapping_add(repetition as u64 + 1);
    }
    assert_eq!(digest, expected_digest);
    println!("work_digest={digest}");
    eprintln!(
        "fragment_forest roles={roles} shared={shared} repetitions={repetitions} digest={digest} workspace_bytes={}",
        size_of::<PersistentSemanticWorkspace>()
    );
}

#[test]
fn fragment_forest_totals_overflow_refuses_before_schedule_publication() {
    let domains = TestDomains::new();
    let (root, probe) = domains.flat_map_of_small_pairs(&[(1, 10)]);
    let mut workspace = PersistentSemanticWorkspace::default();
    workspace.begin_bulk_operation();
    workspace.fragment_schedule_report_totals = (u64::MAX, 0);
    assert!(matches!(
        workspace.hash_root_bulk_preparation(&FixedMapKeyState, &root),
        Err(PersistentMapRejection::CounterOverflow)
    ));
    assert!(workspace.fragment_schedules.is_empty());
    assert!(workspace.fragment_schedule_indices.is_empty());
    workspace.finish_bulk_operation();
    assert_fragment_schedule_report_totals(&workspace);
    drop(root);
    assert!(probe.upgrade().is_none());
}

#[test]
fn persistent_map_fragment_schedule_prunes_to_selected_key_graphs_before_latch() {
    let domains = TestDomains::new();
    let (selected_map, selected_probe) = domains.flat_map_of_small_pairs(&[(1, 10)]);
    let selected_identity = selected_map.fragment_storage_identity().unwrap();
    let (duplicate_loser, duplicate_probe) = domains.flat_map_of_small_pairs(&[(1, 10)]);
    let duplicate_identity = duplicate_loser.fragment_storage_identity().unwrap();
    let (transitive_map, transitive_probe) = domains.flat_map_of_small_pairs(&[(2, 20)]);
    let transitive_identity = transitive_map.fragment_storage_identity().unwrap();
    let selected_nested = PersistentMapStore::from_hamt_pairs_last_wins(
        domains.vm.clone(),
        vec![(small(0), transitive_map)],
    )
    .unwrap()
    .into_nested_root(&domains.vm)
    .unwrap();
    let (selected_nonmap, nonmap_probe) = domains.tuple_of_smalls(&[7]);
    let nonmap_identity = selected_nonmap.fragment_storage_identity().unwrap();
    let (value_only, value_probe) = domains.flat_map_of_small_pairs(&[(9, 90)]);
    let value_identity = value_only.fragment_storage_identity().unwrap();
    let pairs = vec![
        (selected_map, value_only),
        (duplicate_loser, small(11)),
        (selected_nested, small(22)),
        (selected_nonmap, small(33)),
    ];

    let mut workspace = PersistentSemanticWorkspace::default();
    workspace.begin_bulk_operation();
    let mut signatures = Vec::with_capacity(pairs.len());
    for (key, value) in &pairs {
        signatures.push(
            workspace
                .hash_root_with_signature(&FixedMapKeyState, key)
                .unwrap()
                .1,
        );
        workspace.hash_root(&FixedMapKeyState, value).unwrap();
        assert_fragment_schedule_report_totals(&workspace);
    }
    assert_eq!(
        workspace.compare_roots(&pairs[0].0, &pairs[1].0).unwrap(),
        Ordering::Equal
    );
    let selected = [(0, 1), (2, 2), (3, 3)];
    let mut indices = Vec::with_capacity(selected.len());
    let mut scratch = vec![0; selected.len()];
    let pair_bounds =
        prepare_semantic_pair_bounds(&selected, &signatures, &mut indices, &mut scratch).unwrap();
    let nested_bounds = prepare_nested_semantic_bounds(&selected, &signatures).unwrap();
    workspace
        .prune_fragment_schedules_to_selected(&selected, &signatures)
        .unwrap();

    assert_fragment_schedule_report_totals(&workspace);
    assert_eq!(workspace.fragment_schedules.len(), 2);
    assert!(matches!(
        workspace.fragment_schedule_indices.get(&selected_identity),
        Some(Some(_))
    ));
    assert!(matches!(
        workspace
            .fragment_schedule_indices
            .get(&transitive_identity),
        Some(Some(_))
    ));
    assert_eq!(
        workspace.fragment_schedule_indices.get(&nonmap_identity),
        Some(&None)
    );
    assert!(
        !workspace
            .fragment_schedule_indices
            .contains_key(&duplicate_identity)
    );
    assert!(
        !workspace
            .fragment_schedule_indices
            .contains_key(&value_identity)
    );
    assert!(workspace.fragment_signature_identities.is_empty());

    workspace
        .finish_bulk_preparation(
            pair_bounds.0,
            pair_bounds.1,
            nested_bounds,
            MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES,
        )
        .unwrap();
    arm_semantic_reserve_fault(0);
    assert_eq!(
        workspace.compare_roots(&pairs[0].0, &pairs[2].0).unwrap(),
        Ordering::Greater
    );
    assert_eq!(
        workspace.compare_roots(&pairs[2].0, &pairs[3].0).unwrap(),
        Ordering::Greater
    );
    assert_eq!(clear_semantic_reserve_fault(), (true, 0));
    workspace.finish_bulk_operation();
    assert_fragment_schedule_report_totals(&workspace);
    assert!(workspace.fragment_schedules.is_empty());
    assert!(workspace.fragment_schedule_indices.is_empty());
    drop(pairs);
    for probe in [
        selected_probe,
        duplicate_probe,
        transitive_probe,
        nonmap_probe,
        value_probe,
    ] {
        assert!(probe.upgrade().is_none());
    }
}

#[test]
fn persistent_map_fragment_maps_remain_semantic_inside_compound_roots() {
    let domains = TestDomains::new();
    for container in [
        FragmentObjectShape::Tuple,
        FragmentObjectShape::Cons,
        FragmentObjectShape::NativeRecord,
    ] {
        let (stored, stored_probe) = domains.compound_with_flat_map(container, &[(2, 20), (1, 10)]);
        let (query, query_probe) = domains.compound_with_flat_map(container, &[(1, 10), (2, 20)]);
        let mut workspace = PersistentSemanticWorkspace::default();
        assert_eq!(
            workspace.compare_roots(&stored, &query).unwrap(),
            Ordering::Equal
        );
        assert_eq!(
            workspace.hash_root(&FixedMapKeyState, &stored).unwrap(),
            workspace.hash_root(&FixedMapKeyState, &query).unwrap()
        );
        let store = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(stored, small(77))],
        )
        .unwrap();
        assert!(
            store
                .scope(&domains.vm)
                .unwrap()
                .get(&query)
                .unwrap()
                .0
                .is_some()
        );
        drop((query, store));
        assert!(stored_probe.upgrade().is_none());
        assert!(query_probe.upgrade().is_none());
    }
}

#[test]
fn persistent_map_fragment_hamt_miri_fault_replace_remove_and_retirement_matrix() {
    let domains = TestDomains::new();
    let (stored_key, stored_key_probe) = domains.hamt_map_of_small_pairs(&[(1, 10)]);
    let (stored_value, stored_value_probe) = domains.hamt_map_of_small_pairs(&[(2, 20)]);
    let first = PersistentMapStore::from_hamt_pairs_last_wins(
        domains.vm.clone(),
        vec![(stored_key, stored_value)],
    )
    .unwrap();
    let direct_key = PersistentMapStore::from_hamt_pairs_last_wins(
        domains.vm.clone(),
        vec![(small(1), small(10))],
    )
    .unwrap()
    .into_nested_root(&domains.vm)
    .unwrap();
    let direct_value = PersistentMapStore::from_hamt_pairs_last_wins(
        domains.vm.clone(),
        vec![(small(2), small(20))],
    )
    .unwrap()
    .into_nested_root(&domains.vm)
    .unwrap();
    let (found, _) = first.scope(&domains.vm).unwrap().get(&direct_key).unwrap();
    let mut workspace = PersistentSemanticWorkspace::default();
    assert_eq!(
        workspace
            .compare_roots(found.unwrap().value(), &direct_value)
            .unwrap(),
        Ordering::Equal
    );
    let before = first.observe().unwrap();

    let (fault_key, fault_key_probe) = domains.hamt_map_of_small_pairs(&[(3, 30)]);
    let fault_key_identity = fault_key.fragment_storage_identity().unwrap();
    let (fault_value, fault_value_probe) = domains.hamt_map_of_small_pairs(&[(4, 40)]);
    let fault_value_identity = fault_value.fragment_storage_identity().unwrap();
    arm_fault(PersistentMapFault::BeforeKernelMutation);
    let failure = first
        .scope(&domains.vm)
        .unwrap()
        .put(fault_key, fault_value)
        .err()
        .expect("faulted Fragment map mutation must return both roots");
    let (cause, returned_key, returned_value) = failure.into_parts();
    assert_eq!(
        cause,
        PersistentMapRejection::fault_injected(PersistentMapFault::BeforeKernelMutation)
    );
    assert_eq!(first.observe().unwrap(), before);
    assert_eq!(
        returned_key.fragment_storage_identity(),
        Some(fault_key_identity)
    );
    assert_eq!(
        returned_value.fragment_storage_identity(),
        Some(fault_value_identity)
    );
    assert!(fault_key_probe.upgrade().is_some());
    assert!(fault_value_probe.upgrade().is_some());
    drop((returned_key, returned_value));
    assert!(fault_key_probe.upgrade().is_none());
    assert!(fault_value_probe.upgrade().is_none());

    let (replacement_key, replacement_key_probe) = domains.hamt_map_of_small_pairs(&[(1, 10)]);
    let (replacement_value, replacement_value_probe) = domains.hamt_map_of_small_pairs(&[(5, 50)]);
    let second = first
        .scope(&domains.vm)
        .unwrap()
        .put(replacement_key, replacement_value)
        .unwrap()
        .store;
    drop(first);
    assert!(stored_key_probe.upgrade().is_none());
    assert!(stored_value_probe.upgrade().is_none());
    assert!(replacement_key_probe.upgrade().is_some());
    assert!(replacement_value_probe.upgrade().is_some());

    let (removal_key, removal_key_probe) = domains.hamt_map_of_small_pairs(&[(1, 10)]);
    let removed = second
        .scope(&domains.vm)
        .unwrap()
        .remove(&removal_key)
        .unwrap();
    assert!(removed.store.is_empty());
    assert!(removed.removed.is_some());
    drop(removal_key);
    assert!(removal_key_probe.upgrade().is_none());
    drop((second, removed));
    assert!(replacement_key_probe.upgrade().is_none());
    assert!(replacement_value_probe.upgrade().is_none());
}

#[test]
fn persistent_map_fragment_structural_map_semantics_are_iterative_in_128k_debug_stack() {
    let domains = TestDomains::new();
    let mut observations = Vec::new();
    for (shape, depth) in [
        (FragmentObjectShape::FlatMap, 1),
        (FragmentObjectShape::HamtMap, 1),
        (FragmentObjectShape::FlatMap, 10_000),
        (FragmentObjectShape::HamtMap, 10_000),
    ] {
        let (left, left_probe) = domains.nested_structural_map_chain(shape, depth);
        let (right, right_probe) = domains.nested_structural_map_chain(shape, depth);
        let observation = std::thread::Builder::new()
            .name(format!("persistent-map-fragment-semantics-{depth}"))
            .stack_size(128 * 1024)
            .spawn(move || {
                let mut workspace = PersistentSemanticWorkspace::default();
                let left_hash = workspace.hash_root(&FixedMapKeyState, &left).unwrap();
                let right_hash = workspace.hash_root(&FixedMapKeyState, &right).unwrap();
                assert_eq!(left_hash, right_hash);
                assert_eq!(
                    workspace.compare_roots(&left, &right).unwrap(),
                    Ordering::Equal
                );
                let work = workspace.work();
                assert_eq!(work.fragment_schedule_count, 2);
                (
                    work.object_visits,
                    work.fragment_schedule_known_payload_bytes,
                )
            })
            .unwrap()
            .join()
            .unwrap();
        assert!(left_probe.upgrade().is_none());
        assert!(right_probe.upgrade().is_none());
        observations.push(observation);
    }
    assert!(observations[2].0 > observations[0].0);
    assert!(observations[3].0 > observations[1].0);
    assert!(observations[2].1 > observations[0].1);
    assert!(observations[3].1 > observations[1].1);
}

#[test]
fn inline_literal_cohort_never_reserves_fragment_schedule_roots() {
    let root = small(7);
    let roots = vec![&root; 8_192];
    let mut workspace = PersistentSemanticWorkspace::default();
    arm_semantic_reserve_fault(0);
    let result = workspace.prepare_module_literal_fragment_schedule(&roots, &[], None);
    let fault = clear_semantic_reserve_fault();
    result.unwrap();
    assert_eq!(
        fault,
        (true, 0),
        "inline roots must not attempt a Fragment reserve"
    );
    assert_eq!(workspace.work().fragment_schedule_count, 0);
}

#[test]
fn selected_module_literal_hash_ignores_unrelated_cohort_maps() {
    let domains = TestDomains::new();
    let (building, _, _, leaf) = domains.module_literal_nested_map_building();
    let schedule = prepare_module_literal_fragment_map_schedule(&building).unwrap();
    let lineage = schedule
        .compact_module_literal_lineage(&building, 1)
        .unwrap();
    let shared = building
        .retain_module_literal_map_lineage(lineage)
        .unwrap()
        .seal()
        .unwrap()
        .into_shared()
        .unwrap();
    let roots = shared.publish_module_literal_public_roots().unwrap();
    let selected = roots.get(0).unwrap().select_internal_root(leaf).unwrap();
    let root = PersistentRoot::from_module_literal_fragment(selected);
    let mut workspace = PersistentSemanticWorkspace::default();
    workspace.hash_root(&FixedMapKeyState, &root).unwrap();
    let work = workspace.work();
    // The bounded path validates the root, then hashes it.
    assert_eq!(work.object_visits, 2);
    assert_eq!(
        work.fragment_schedule_count, 0,
        "a selected empty tuple must not schedule its unrelated sibling maps"
    );
    assert!(
        workspace
            .exact_equal_operation(&root, &root, MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES)
            .unwrap()
    );
}

#[test]
fn module_literal_large_flat_route_counts_live_compaction_payload() {
    let domains = TestDomains::new();
    let proof = execution_word_proof();
    let segment = SegmentId::new(1).unwrap();
    let pair_count = 33_usize;
    let keys_offset = pair_count + 3;
    let mut words = vec![
        proof
            .fragment_header(ObjectKind::FlatMap, u64::try_from(pair_count + 2).unwrap())
            .unwrap(),
        FragmentStorageWord::from_region_set_scalar(u64::try_from(pair_count).unwrap()),
        proof.fragment_local(
            FragmentReferenceKind::Boxed,
            segment,
            WordOffset::new(u64::try_from(keys_offset).unwrap()).unwrap(),
        ),
    ];
    words.extend((0..pair_count).map(|key| {
        proof
            .fragment_small(100 + i64::try_from(key).unwrap())
            .unwrap()
    }));
    words.push(
        proof
            .fragment_header(ObjectKind::Tuple, u64::try_from(pair_count).unwrap())
            .unwrap(),
    );
    words.extend(
        (0..pair_count).map(|key| proof.fragment_small(i64::try_from(key).unwrap()).unwrap()),
    );
    let starts = vec![
        proof.fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::FlatMap),
        proof.fragment_object_start(
            WordOffset::new(u64::try_from(keys_offset).unwrap()).unwrap(),
            FragmentObjectShape::Tuple,
        ),
    ];
    let extent = WordCount::new(u64::try_from(words.len()).unwrap()).unwrap();
    let structural = proof.structural_fragment_segment(segment, extent, words, starts);
    let roots = vec![proof.fragment_root_location(
        FragmentRootShape::Boxed,
        segment,
        WordOffset::new(0).unwrap(),
    )];
    let candidate = proof.fragment_storage_seal_candidate(vec![structural], roots);
    let (storage, _) = candidate.seal().unwrap().into_parts();
    let building = domains
        .fragment_domain
        .begin_local(
            storage,
            domains.fragment_domain.empty_local_manifest().unwrap(),
        )
        .unwrap();
    let map = building.module_literal_resolve_root(0).unwrap();
    let schedule = prepare_module_literal_fragment_map_schedule(&building).unwrap();
    let route = schedule.route_layouts[schedule.map_index(map).unwrap()]
        .as_ref()
        .expect("the large raw Flat map retains its output route");
    let schedule_without_routes = schedule.report.retained_map_locus_bytes
        + schedule.report.retained_order_range_bytes
        + schedule.report.retained_pair_index_bytes
        + schedule.report.retained_hamt_leaf_bytes
        + schedule.report.retained_postorder_bytes
        + schedule.report.retained_map_index_entry_payload_bytes;
    let route_payload_floor = schedule.route_layouts.capacity()
        * size_of::<Option<Arc<PreparedFragmentMapRoute>>>()
        + size_of::<PreparedFragmentMapRoute>()
        + route.pair_hashes.capacity() * size_of::<u64>()
        + size_of::<HamtRouteLayout>()
        + route.layout.children.capacity() * size_of::<HamtRouteNode>()
        + route.layout.starts.capacity() * size_of::<HamtRouteStart>();
    assert!(
        schedule.report.retained_known_payload_bytes
            >= schedule_without_routes + route_payload_floor as u64
    );
    let lineage = schedule
        .compact_module_literal_lineage(&building, 1)
        .unwrap();
    let report = lineage[0].report();
    assert_eq!(
        report.planner_retained_known_payload_bytes,
        schedule.report.retained_known_payload_bytes
    );
    assert!(
        report.compaction_peak_known_payload_bytes
            >= report.planner_retained_known_payload_bytes + report.retained_requested_bytes
    );
}

#[test]
fn module_literal_map_lineage_freezes_one_threshold_and_public_root_partition() {
    let domains = TestDomains::new();
    let before = domains.fragment_domain.lifecycle_snapshot();
    let (building, top, nested, leaf) = domains.module_literal_nested_map_building();
    let registered = domains.fragment_domain.lifecycle_snapshot();
    let schedule = prepare_module_literal_fragment_map_schedule(&building).unwrap();
    assert_eq!(schedule.report.map_count, 2);
    assert_eq!(schedule.report.pair_count, 34);
    assert_eq!(
        schedule.report.retained_postorder_bytes,
        2 * size_of::<usize>() as u64
    );
    let lineage = schedule
        .compact_module_literal_lineage(&building, 1)
        .unwrap();
    let report = lineage[0].report();
    assert_eq!(report.public_root_count, 1);
    assert_eq!(report.internal_root_count, 2);
    assert_eq!(report.map_count, 2);
    assert_eq!(report.flat_pair_count, 1);
    assert_eq!(report.hamt_map_count, 1);
    assert_eq!(lineage[0].flat_order(nested), Some(&[0][..]));
    assert_eq!(lineage[0].large_postorder(), &[0]);
    assert_eq!(lineage[0].large_map(0), Some((top, 33)));
    assert_eq!(lineage[0].internal_root_ordinal(nested).unwrap().get(), 2);
    assert_eq!(lineage[0].internal_root_ordinal(leaf).unwrap().get(), 3);
    assert!(matches!(
        lineage[0].representation(top),
        Some(ModuleLiteralMapRepresentation::Hamt {
            state_index: 0,
            pair_count: 33
        })
    ));
    assert!(matches!(
        lineage[0].representation(nested),
        Some(ModuleLiteralMapRepresentation::Flat {
            order_start: 0,
            pair_count: 1
        })
    ));
    let expected_retained_bytes = size_of::<ModuleLiteralMapLineage>()
        + 2 * size_of::<ModuleLiteralMapLineageEntry>()
        + size_of::<usize>()
        + size_of::<usize>()
        + size_of::<usize>()
        + 2 * size_of::<ModuleLiteralInternalRootEntry>();
    assert_eq!(
        report.retained_requested_bytes,
        expected_retained_bytes as u64
    );
    assert_eq!(report.retained_requested_allocations, 6);
    assert_eq!(
        report.planner_retained_known_payload_bytes,
        schedule.report.retained_known_payload_bytes
    );
    assert!(
        report.compaction_peak_known_payload_bytes
            >= report
                .planner_retained_known_payload_bytes
                .checked_add(report.retained_requested_bytes)
                .unwrap()
    );
    assert!(report.hash_table_bucket_bytes.is_none());
    assert!(report.allocator_header_bytes.is_none());
    assert!(report.rss_bytes.is_none());

    let retained_bytes = report.retained_requested_bytes;
    let retained_allocations = report.retained_requested_allocations;
    let building = building.retain_module_literal_map_lineage(lineage).unwrap();
    let retained = domains.fragment_domain.lifecycle_snapshot();
    assert_eq!(
        retained.live_backing_requested_bytes,
        registered.live_backing_requested_bytes + retained_bytes
    );
    assert_eq!(
        retained.live_backing_requested_allocations,
        registered.live_backing_requested_allocations + retained_allocations
    );
    let shared = building.seal().unwrap().into_shared().unwrap();
    assert_eq!(
        shared.publish_roots().unwrap_err(),
        super::super::fragment_lifecycle::SharedRootPublicationRejection::InvalidRoot
    );
    let roots = shared.publish_module_literal_public_roots().unwrap();
    assert_eq!(roots.len(), 1);
    assert_eq!(roots.get(0).unwrap().resolve().unwrap(), top);
    drop((roots, shared));
    let retired = domains.fragment_domain.lifecycle_snapshot();
    assert_eq!(
        retired.live_backing_requested_bytes,
        before.live_backing_requested_bytes
    );
    assert_eq!(
        retired.live_backing_requested_allocations,
        before.live_backing_requested_allocations
    );
    assert_eq!(retired.live_registrations, before.live_registrations);
    assert_eq!(retired.retirements, before.retirements + 1);
}

#[test]
fn module_literal_map_lineage_reserve_faults_leave_building_authority_intact() {
    let domains = TestDomains::new();
    let before = domains.fragment_domain.lifecycle_snapshot();
    let (baseline_building, _, _, _) = domains.module_literal_nested_map_building();
    let baseline_schedule =
        prepare_module_literal_fragment_map_schedule(&baseline_building).unwrap();
    arm_semantic_reserve_fault(usize::MAX);
    let baseline_lineage = baseline_schedule
        .compact_module_literal_lineage(&baseline_building, 1)
        .unwrap();
    let (armed, reserve_attempts) = clear_semantic_reserve_fault();
    assert!(armed);
    assert!(reserve_attempts > 0);
    drop((baseline_lineage, baseline_schedule, baseline_building));

    for ordinal in 0..reserve_attempts {
        let (building, _, _, _) = domains.module_literal_nested_map_building();
        let identity = building.module_literal_identity();
        let schedule = prepare_module_literal_fragment_map_schedule(&building).unwrap();
        arm_semantic_reserve_fault(ordinal);
        assert!(matches!(
            schedule.compact_module_literal_lineage(&building, 1),
            Err(PersistentMapRejection::Storage { .. })
        ));
        assert!(!clear_semantic_reserve_fault().0);
        assert_eq!(building.module_literal_identity(), identity);
        assert_eq!(building.module_literal_root_count(), 3);
        drop((schedule, building));
        let live = domains.fragment_domain.lifecycle_snapshot();
        assert_eq!(
            live.live_backing_requested_bytes,
            before.live_backing_requested_bytes
        );
        assert_eq!(
            live.live_backing_requested_allocations,
            before.live_backing_requested_allocations
        );
        assert_eq!(live.live_registrations, before.live_registrations);
    }
}

#[test]
fn module_literal_map_lineage_source_guard_keeps_one_ownerless_authority() {
    let store_source = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/execution_word/persistent_map_store.rs"
    ));
    let lifecycle_source = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/execution_word/fragment_lifecycle.rs"
    ));
    let store_production = store_source
        .split_once("\n#[cfg(test)]\nmod tests")
        .unwrap()
        .0;
    let lifecycle_production = lifecycle_source
        .split_once("\n#[cfg(test)]\nmod tests")
        .unwrap()
        .0;
    let lineage_start = store_production
        .find("pub(super) struct ModuleLiteralMapLineage {")
        .unwrap();
    let lineage_end = store_production[lineage_start..]
        .find("pub(super) type ModuleLiteralMapLineageOwner")
        .map(|offset| lineage_start + offset)
        .unwrap();
    let lineage = &store_production[lineage_start..lineage_end];
    for forbidden in [
        "Arc<",
        "PersistentMapStore",
        "PersistentRoot",
        "SharedFragmentRoot",
        "FragmentHeapCopySource",
    ] {
        assert!(
            !lineage.contains(forbidden),
            "module literal lineage must not own {forbidden}"
        );
    }
    assert_eq!(size_of::<ModuleLiteralMapRepresentation>(), 24);
    assert_eq!(size_of::<ModuleLiteralMapLineageEntry>(), 40);
    assert_eq!(size_of::<ModuleLiteralInternalRootEntry>(), 24);
    assert_eq!(size_of::<ModuleLiteralMapLineageReport>(), 120);
    assert_eq!(size_of::<ModuleLiteralMapLineage>(), 248);
    assert_eq!(size_of::<ModuleLiteralMapLineageOwner>(), 8);
    assert_eq!(
        store_production
            .matches(
                "pub(super) type ModuleLiteralMapLineageOwner = Box<[ModuleLiteralMapLineage; 1]>;"
            )
            .count(),
        1
    );
    let compact_start = store_production
        .find("pub(super) fn compact_module_literal_lineage(")
        .unwrap();
    let compact_end = store_production[compact_start..]
        .find("\n    fn map_index(")
        .map(|offset| compact_start + offset)
        .unwrap();
    let compact = &store_production[compact_start..compact_end];
    assert!(compact.contains(".filter(|order| order.pair_count <= PERSISTENT_FLAT_MAP_LIMIT)"));
    assert!(
        compact.contains("let representation = if order.pair_count <= PERSISTENT_FLAT_MAP_LIMIT")
    );
    assert!(compact.contains("let mut loader_positions = [usize::MAX; PERSISTENT_FLAT_MAP_LIMIT]"));
    assert_eq!(
        lifecycle_production
            .matches("module_literal_map_lineage: Option<ModuleLiteralMapLineageOwner>,")
            .count(),
        1
    );
    assert_eq!(
        lifecycle_production
            .matches("pub(super) fn publish_module_literal_public_roots(")
            .count(),
        1
    );
    assert_eq!(
        lifecycle_production
            .matches("pub(super) fn mint_module_literal_internal_root(")
            .count(),
        1
    );
    assert_eq!(
        store_production
            .matches("PersistentRoot::from_module_literal_fragment(root)")
            .count(),
        2
    );
    assert_eq!(
        store_production
            .matches("PersistentNestedStoreEdge::from_shared(store)")
            .count(),
        3,
        "module and persistent literal producers plus the forest own shared Store imports"
    );
    let literal_store_start = store_production
        .find("fn build_immutable_literal_hamt_store(")
        .unwrap();
    let literal_store_end = store_production[literal_store_start..]
        .find("\n}\n")
        .map(|offset| literal_store_start + offset)
        .unwrap();
    let literal_store = &store_production[literal_store_start..literal_store_end];
    assert_eq!(
        literal_store
            .matches("PersistentMapStore::from_pair_vec(")
            .count(),
        1,
        "immutable literal HAMTs must use the sole bulk Store authority"
    );
    assert_eq!(
        literal_store
            .matches("PersistentMapBulkCohortPolicy::ImmutableLiteralShared {")
            .count(),
        1,
        "only the purpose Store constructor may select shared literal cohorts"
    );
    assert_eq!(
        store_production
            .matches("PersistentMapBulkCohortPolicy::ImmutableLiteralShared {")
            .count(),
        2,
        "the shared literal cohort policy has one mint and one qualification role"
    );
    assert_eq!(
        store_production
            .matches("cohort_policy: PersistentMapBulkCohortPolicy")
            .count(),
        1,
        "the sole bulk Store authority owns the cohort policy"
    );
}

#[test]
fn module_literal_hamt_store_census_deduplicates_multi_root_graphs() {
    let domains = TestDomains::new();
    let inner = Arc::new(
        PersistentMapStore::from_hamt_pairs_reject_duplicates(
            domains.vm.clone(),
            vec![(small(1), small(11))],
        )
        .unwrap(),
    );
    let left = Arc::new(
        PersistentMapStore::from_hamt_pairs_reject_duplicates(
            domains.vm.clone(),
            vec![(
                small(2),
                PersistentRoot::from_nested_store_edge(PersistentNestedStoreEdge::from_shared(
                    Arc::clone(&inner),
                )),
            )],
        )
        .unwrap(),
    );
    let right = Arc::new(
        PersistentMapStore::from_hamt_pairs_reject_duplicates(
            domains.vm.clone(),
            vec![(
                small(3),
                PersistentRoot::from_nested_store_edge(PersistentNestedStoreEdge::from_shared(
                    Arc::clone(&inner),
                )),
            )],
        )
        .unwrap(),
    );
    let stores = [
        Arc::clone(&left),
        Arc::clone(&inner),
        Arc::clone(&right),
        Arc::clone(&inner),
    ];
    let report = observe_module_literal_hamt_stores(&stores).unwrap();
    assert_eq!(report.store_count, 3);
    assert_eq!(report.retained_requested_allocations, 12);
    assert!(report.retained_requested_payload_bytes > 3 * size_of::<PersistentMapStore>() as u64);
    assert!(report.transient_census_known_payload_bytes > 0);
    assert!(report.transient_census_known_allocations > 0);
    assert_eq!(
        report.simultaneous_known_payload_bytes,
        report.retained_requested_payload_bytes + report.transient_census_known_payload_bytes
    );
    assert!(report.physical_event_walker_inline_bytes > 0);
    assert!(report.census_control_inline_bytes > 0);
    assert!(report.hash_table_bucket_bytes.is_none());
    assert!(report.allocator_header_bytes.is_none());
    assert!(report.rss_bytes.is_none());
    let unique_only = observe_module_literal_hamt_stores([&left, &right]).unwrap();
    assert_eq!(unique_only, report);

    let forest = PersistentSemanticForest::from_store_cohort(&stores).unwrap();
    assert_eq!(
        forest.cohort_census(),
        PersistentSemanticRootCensus {
            objects: 3,
            fields: 6,
        }
    );
    for root in 0..stores.len() {
        forest.validate_root(root).unwrap();
    }
    assert_eq!(
        forest
            .roots
            .iter()
            .filter(|root| root.is_nested_map())
            .count()
            + forest.nested_stores.len(),
        7
    );
}

#[test]
fn persistent_map_fragment_schedule_reserve_faults_return_exact_bulk_source() {
    let domains = TestDomains::new();
    let (baseline_key, baseline_probe) =
        domains.flat_map_of_small_pairs(&[(3, 30), (1, 10), (2, 20)]);
    arm_semantic_reserve_fault(usize::MAX);
    let baseline = PersistentMapStore::from_hamt_pairs_last_wins(
        domains.vm.clone(),
        vec![(baseline_key, small(99))],
    )
    .unwrap();
    let (armed, reserve_attempts) = clear_semantic_reserve_fault();
    assert!(armed);
    assert!(reserve_attempts > 0);
    drop(baseline);
    assert!(baseline_probe.upgrade().is_none());

    for ordinal in 0..reserve_attempts {
        let (key, probe) = domains.flat_map_of_small_pairs(&[(3, 30), (1, 10), (2, 20)]);
        let pairs = vec![(key, small(99))];
        let source_ptr = pairs.as_ptr();
        let source_capacity = pairs.capacity();
        arm_semantic_reserve_fault(ordinal);
        let error = match PersistentMapStore::from_hamt_pairs_last_wins(domains.vm.clone(), pairs) {
            Ok(_) => panic!("Fragment schedule reserve ordinal {ordinal} must reject"),
            Err(error) => error,
        };
        let (cause, pairs) = error.into_parts();
        assert!(matches!(cause, PersistentMapRejection::Storage { .. }));
        assert_eq!(pairs.as_ptr(), source_ptr);
        assert_eq!(pairs.capacity(), source_capacity);
        assert!(probe.upgrade().is_some());
        assert!(!clear_semantic_reserve_fault().0);
        drop(pairs);
        assert!(probe.upgrade().is_none());
    }
}

#[test]
fn persistent_map_nested_store_contains_hostile_retirement_during_drop_and_unwind() {
    struct DropStore(Option<PersistentMapStore>);

    impl Drop for DropStore {
        fn drop(&mut self) {
            drop(self.0.take());
        }
    }

    let normal_domains = TestDomains::new();
    let normal_hostile_drops = Arc::new(AtomicUsize::new(0));
    let normal_sibling_drops = Arc::new(AtomicUsize::new(0));
    let hostile = hostile_resource(Arc::clone(&normal_hostile_drops));
    let sibling = counted_resource(Arc::clone(&normal_sibling_drops));
    let (hostile_root, hostile_probe) = normal_domains.resource(hostile.clone());
    let (sibling_root, sibling_probe) = normal_domains.resource(sibling.clone());
    let inner = PersistentMapStore::from_hamt_pairs_last_wins(
        normal_domains.vm.clone(),
        vec![(small(1), hostile_root), (small(2), sibling_root)],
    )
    .unwrap()
    .into_nested_root(&normal_domains.vm)
    .unwrap();
    let outer = terminal_store_with_value(&normal_domains.vm, inner);
    drop((hostile, sibling));
    assert!(catch_unwind(AssertUnwindSafe(|| drop(outer))).is_ok());
    assert!(hostile_probe.upgrade().is_none());
    assert!(sibling_probe.upgrade().is_none());
    assert_eq!(normal_hostile_drops.load(AtomicOrdering::Relaxed), 1);
    assert_eq!(normal_sibling_drops.load(AtomicOrdering::Relaxed), 1);

    let unwind_domains = TestDomains::new();
    let unwind_hostile_drops = Arc::new(AtomicUsize::new(0));
    let hostile = hostile_resource(Arc::clone(&unwind_hostile_drops));
    let (hostile_root, hostile_probe) = unwind_domains.resource(hostile.clone());
    let nested = terminal_store_with_value(&unwind_domains.vm, hostile_root)
        .into_nested_root(&unwind_domains.vm)
        .unwrap();
    let outer = terminal_store_with_value(&unwind_domains.vm, nested);
    drop(hostile);
    let result = catch_unwind(AssertUnwindSafe(|| {
        let _drop_store = DropStore(Some(outer));
        panic!("outer unwind sentinel");
    }));
    assert!(result.is_err());
    assert!(hostile_probe.upgrade().is_none());
    assert_eq!(unwind_hostile_drops.load(AtomicOrdering::Relaxed), 1);
}

#[test]
fn point_binary_validation_retains_preparation_budgets_and_fallback_work() {
    let domains = TestDomains::new();
    let (inline, _) = domains.inline_binary(&[0xa5, 0x80], 9);
    let (leased, _) = domains.leased_binary(
        BinaryStorage::ordinary(Arc::from(vec![0xa5; 66])),
        ObjectKind::BitBinary,
        519,
        3,
    );
    let (compound, _) = domains.tuple_of_smalls(&[1, 2, 3]);
    let immediate = small(7);
    for root in [&inline, &leased, &compound, &immediate] {
        for limit in [
            0,
            1,
            64,
            256,
            1024,
            MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES,
        ] {
            let mut validated = PersistentSemanticWorkspace::default();
            match validated.validate_point_value(root, limit) {
                Ok(()) => {
                    let work = validated.work();
                    assert_eq!(work.mixer_finishes, 0, "value validation does not hash");
                    assert!(work.equality_stack_capacity >= work.equality_stack_peak_len);
                    assert!(work.equality_seen_capacity >= work.equality_seen_peak_len);
                    assert!(work.scratch_peak_known_payload_bytes <= limit as u64);
                    if std::ptr::eq(root, &compound) {
                        assert!(work.object_visits >= 1);
                        assert!(work.field_visits >= 6);
                    }
                }
                Err(PersistentMapRejection::SemanticWorkspaceLimit {
                    limit: Some(rejected),
                }) => {
                    assert_eq!(rejected.configured_known_payload_bytes, limit);
                    assert!(rejected.required_known_payload_bytes > limit);
                    assert_ne!(limit, MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES);
                }
                Err(other) => panic!("valid value validation rejected: {other:?}"),
            }
        }
    }
}

#[test]
fn point_binary_validation_keeps_key_routing_and_refused_value_custody() {
    let domains = TestDomains::new();
    let empty = PersistentMapStore::new_hamt_dynamic(domains.vm.clone());
    let (key, _) = domains.inline_binary(&[0x5a], 8);
    let (value, value_probe) = domains.leased_binary(
        BinaryStorage::ordinary(Arc::from(vec![0xa5; 66])),
        ObjectKind::Binary,
        520,
        3,
    );
    let expected_hash = empty.map_update_hash_for_test(&key).unwrap();
    arm_fault(PersistentMapFault::BeforeKernelMutation);
    let failure = empty
        .scope(&domains.vm)
        .unwrap()
        .put(key, value)
        .err()
        .unwrap();
    assert_eq!(
        failure.cause(),
        &PersistentMapRejection::fault_injected(PersistentMapFault::BeforeKernelMutation)
    );
    assert!(value_probe.upgrade().is_some());
    let (_, key, value) = failure.into_parts();
    assert_eq!(empty.map_update_hash_for_test(&key).unwrap(), expected_hash);
    let inserted = empty.scope(&domains.vm).unwrap().put(key, value).unwrap();
    let (query, _) = domains.inline_binary(&[0x5a], 8);
    let (entry, _) = inserted
        .store
        .scope(&domains.vm)
        .unwrap()
        .get(&query)
        .unwrap();
    let entry = entry.unwrap();
    let (expected, _) = domains.leased_binary(
        BinaryStorage::ordinary(Arc::from(vec![0xa5; 66])),
        ObjectKind::Binary,
        520,
        3,
    );
    assert!(semantic_equal(entry.value(), &expected).unwrap().0);
    drop(entry);
    drop(inserted);
    assert!(value_probe.upgrade().is_none());
}

#[test]
fn canonical_empty_tuple_and_legacy_fragment_share_exact_map_key_and_hashes() {
    let domains = TestDomains::new();
    let canonical = PersistentRoot::inline(PortableImmediate::empty_tuple());
    let (legacy, _) = domains.tuple_of_smalls(&[]);
    let canonical_source = PersistentRootSemanticSource::new(&canonical).unwrap();
    let legacy_source = PersistentRootSemanticSource::new(&legacy).unwrap();
    assert!(
        exact_semantic_equal(&canonical_source, &legacy_source)
            .unwrap()
            .0
    );
    assert!(
        exact_semantic_equal(&legacy_source, &canonical_source)
            .unwrap()
            .0
    );
    assert_eq!(
        exact_semantic_hash(&FixedMapKeyState, &canonical_source)
            .unwrap()
            .0,
        exact_semantic_hash(&FixedMapKeyState, &legacy_source)
            .unwrap()
            .0
    );
    let hash = |source: &PersistentRootSemanticSource<'_>| {
        super::super::otp_internal_hash::otp_internal_hash_source(
            source,
            source.root_value().unwrap(),
        )
        .unwrap()
    };
    assert_eq!(hash(&canonical_source), hash(&legacy_source));
    for (stored, query) in [(canonical.clone(), legacy.clone()), (legacy, canonical)] {
        let store = PersistentMapStore::new_hamt_dynamic(domains.vm.clone())
            .scope(&domains.vm)
            .unwrap()
            .put(stored, small(41))
            .unwrap()
            .store;
        let (found, _) = store.scope(&domains.vm).unwrap().get(&query).unwrap();
        assert_small(found.unwrap().value(), 41);
    }
}

#[test]
fn high_local_port_hash_keeps_full_id_across_semantic_sources() {
    use super::super::otp_internal_hash::{
        otp_internal_hash_scalar, otp_internal_hash_source, otp_local_port_word,
    };

    let domains = TestDomains::new();
    // These fixed mixer vectors independently pin the 60-bit local projection.
    // They intentionally do not pin OTP's process-table-dependent port word.
    for (id, word, digest) in [
        (1, 0x17, 0xc77e_7623_6bac_4799),
        ((1_u64 << 32) + 1, 0x0010_0000_0017, 0xd3c6_dda8_1a9b_f09f),
        ((1_u64 << 40) + 1, 0x1000_0000_0017, 0x8c5d_36dc_2ef2_dc17),
        (
            (1_u64 << 60) - 1,
            0xffff_ffff_ffff_fff7,
            0xeae0_70a0_1b34_ac5c,
        ),
    ] {
        assert_eq!(otp_local_port_word(id), word);
        let local = SemanticScalar::LocalIdentity(SemanticLocalIdentity::Port { id });
        assert_eq!(otp_internal_hash_scalar(&local).unwrap(), digest);

        let port = domains.vm.mint_port(id).unwrap();
        let canonical = SemanticScalar::CanonicalIdentity(SemanticCanonicalIdentity::port(
            &port,
            port.node_atom().clone(),
            port.creation(),
        ));
        assert_eq!(otp_internal_hash_scalar(&canonical).unwrap(), digest);

        let (root, _) = domains.local_port(id);
        let source = PersistentRootSemanticSource::new(&root).unwrap();
        assert_eq!(
            otp_internal_hash_source(&source, source.root_value().unwrap()).unwrap(),
            digest
        );
    }
}

#[test]
fn flat_map_scan_preserves_semantic_order_over_original_physical_pairs() {
    let domains = TestDomains::new();
    let (root, probe) =
        domains.compound_with_flat_map(FragmentObjectShape::Tuple, &[(3, 30), (1, 10), (2, 20)]);
    let forest = PersistentSemanticForest::from_persistent_binding_roots(small(7), root).unwrap();
    let source = forest.root(1).unwrap();
    let SemanticValue::Object(container) = source.root_value().unwrap() else {
        panic!("the original tuple must remain compound");
    };
    let SemanticValue::Object(map) = source.object_field_value(container, 0).unwrap() else {
        panic!("the tuple contains its original map");
    };
    let small_value = |value| match value {
        SemanticValue::Scalar(SemanticScalar::Small(value)) => value.value(),
        _ => panic!("the fixture field is an integer"),
    };
    source
        .with_flat_map_view(map, |view| {
            let view = view.expect("the original Fragment map is physically Flat");
            let physical = view.projection.pair(0).unwrap().0.decode().unwrap();
            assert!(
                matches!(physical, DecodedFragmentStorageWord::Small(3)),
                "physical order must differ from semantic order for this law"
            );
            assert_ne!(view.pair_indices, &[0, 1, 2]);
            for (index, expected) in [1, 2, 3, 10, 20, 30].into_iter().enumerate() {
                assert_eq!(small_value(view.field(index)?), expected);
                assert_eq!(
                    small_value(source.object_field_value(map, index)?),
                    expected
                );
            }
            assert!(matches!(
                view.field(6),
                Err(PersistentMapRejection::InvalidFragmentProjection)
            ));
            Ok(())
        })
        .unwrap();
    drop(forest);
    assert!(probe.upgrade().is_none());
}

#[test]
fn lookup_root_checked_immediate_fast_path_and_compact_rejection_layout() {
    assert!(size_of::<PersistentMapRejection>() <= 16);
    assert!(size_of::<Result<u64, PersistentMapRejection>>() <= 16);

    // OOM fallback representations clone, format, and classify without panicking.
    let oom_limit = PersistentMapRejection::SemanticWorkspaceLimit { limit: None };
    assert_eq!(oom_limit.clone(), oom_limit);
    assert!(
        oom_limit
            .to_string()
            .contains("exceeded configured known payload limit")
    );
    assert_eq!(
        crate::ResidentPersistentTermRejection::from(oom_limit),
        crate::ResidentPersistentTermRejection::SystemLimit
    );
    let oom_storage = PersistentMapRejection::Storage {
        stage: ColdStaticStr(None),
    };
    assert_eq!(oom_storage.clone(), oom_storage);
    assert_eq!(
        crate::ResidentPersistentTermRejection::from(oom_storage),
        crate::ResidentPersistentTermRejection::Allocation {
            stage: "persistent map storage"
        }
    );

    let domains = TestDomains::new();
    let other_domains = TestDomains::new();
    let (foreign_pid, _) = other_domains.local_pid(7, 2);
    let nil_key = PersistentRoot::inline(PortableImmediate::nil());
    let empty_tuple_key = PersistentRoot::inline(PortableImmediate::empty_tuple());

    let pairs = vec![
        (small(-42), small(100)),
        (atom("tls_key"), small(200)),
        (nil_key.clone(), small(300)),
        (empty_tuple_key.clone(), small(400)),
        (domains.local_pid(7, 2).0, small(500)),
        (domains.local_port(19).0, small(600)),
        (domains.tuple_of_smalls(&[1, 2]).0, small(700)),
    ];
    let store = PersistentMapStore::from_hamt_pairs_last_wins(domains.vm.clone(), pairs).unwrap();

    for (key, expected) in [
        (small(-42), Some(100)),
        (small(99), None),
        (atom("tls_key"), Some(200)),
        (atom("absent_atom"), None),
        (nil_key, Some(300)),
        (empty_tuple_key, Some(400)),
        (domains.local_pid(7, 2).0, Some(500)),
        (domains.local_pid(8, 2).0, None),
        (domains.local_port(19).0, Some(600)),
        (domains.local_port(23).0, None),
        (domains.tuple_of_smalls(&[1, 2]).0, Some(700)),
    ] {
        let actual = store
            .lookup_root_checked(&key)
            .unwrap()
            .and_then(|val| val.as_inline().and_then(PortableImmediate::as_small));
        assert_eq!(actual, expected);
    }

    assert_eq!(
        store.lookup_root_checked(&foreign_pid).unwrap_err(),
        PersistentMapRejection::ForeignRoot
    );

    // Full-hash collision between a compound key and an immediate key falls back
    // cleanly past the compound candidate and finds the immediate entry.
    let (probe_pid, _) = domains.local_pid(7, 2);
    let forced_hash = MapKeyHash64::from_raw(
        PersistentSemanticWorkspace::default()
            .hash_root(&FixedMapKeyState, &probe_pid)
            .unwrap(),
    );
    let mut builder = PersistentSemanticWorkspace::default();
    let Ok(first_insert) = OtpHamtMap::new().insert(
        forced_hash,
        domains.tuple_of_smalls(&[1, 2]).0,
        small(11),
        InsertPolicy::Put,
        &PersistentSemantics,
        &mut builder,
        &PersistentValueIdentity,
    ) else {
        panic!("first preplanned collision insert must succeed");
    };
    let Ok(second_insert) = first_insert.into_parts().map.insert(
        forced_hash,
        domains.local_pid(7, 2).0,
        small(22),
        InsertPolicy::Put,
        &PersistentSemantics,
        &mut builder,
        &PersistentValueIdentity,
    ) else {
        panic!("second preplanned collision insert must succeed");
    };
    let collision_store = PersistentMapStore {
        vm: domains.vm.clone(),
        map: second_insert.into_parts().map,
        order_lineage: PersistentMapOrderLineage::HamtDynamic,
    };
    assert_eq!(
        collision_store
            .lookup_root_checked(&probe_pid)
            .unwrap()
            .unwrap()
            .as_inline()
            .and_then(PortableImmediate::as_small),
        Some(22)
    );
    assert!(
        collision_store
            .lookup_root_checked(&domains.local_pid(8, 2).0)
            .unwrap()
            .is_none()
    );
}
