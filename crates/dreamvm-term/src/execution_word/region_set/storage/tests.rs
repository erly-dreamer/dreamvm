mod b5_families;
mod b5_lifecycle;
mod basics;
mod binary;
mod custody;
mod detach;
mod flat_merge;
mod fragment_heap_copy;
mod imported_build;
mod inline_exact;
mod inline_map_query;
mod lexical_projection;
mod local_opener;
mod map_semantic;
mod map_update;
mod pins;
mod portable_hash;
mod shared_copy_size;
mod term_builder;
mod term_order;
mod young_cursor;
mod young_minor;
#[cfg(miri)]
use fragment_heap_copy::{
    fragment_heap_copy_binary_allocation_fault_is_pre_candidate_and_atomic,
    fragment_heap_copy_binary_faults_preserve_inhabited_owner_and_source_root,
    fragment_heap_copy_binary_import_has_exact_inhabited_layout_delta,
    fragment_heap_copy_closed_resource_survives_grow_and_collect,
    fragment_heap_copy_distinct_resource_loci_keep_distinct_slots_and_state,
    fragment_heap_copy_existing_relocation_faults_keep_resource_source_live,
    fragment_heap_copy_external_identities_alias_relocate_collect_and_release_one_incarnation,
    fragment_heap_copy_faults_preserve_destination_and_retire_source,
    fragment_heap_copy_fun_allocation_and_child_faults_are_failure_atomic,
    fragment_heap_copy_fun_preserves_metadata_aliases_growth_collection_and_retirement,
    fragment_heap_copy_identity_faults_are_import_relative_on_inhabited_owner,
    fragment_heap_copy_installs_inline_binary_families_without_a_cold_owner,
    fragment_heap_copy_installs_one_fresh_lease_for_aliased_binary_locus,
    fragment_heap_copy_leased_bitbinary_and_distinct_loci_keep_exact_slots,
    fragment_heap_copy_magic_aliases_and_distinct_loci_have_exact_cold_geometry,
    fragment_heap_copy_magic_existing_relocation_and_two_slot_faults_are_atomic,
    fragment_heap_copy_magic_faults_preserve_inhabited_owner_roots_and_shell,
    fragment_heap_copy_magic_moves_across_receiver_growth_and_collection_without_save,
    fragment_heap_copy_mixed_binary_resource_order_is_manifest_independent,
    fragment_heap_copy_native_record_faults_preserve_inhabited_owner,
    fragment_heap_copy_native_source_retires_before_final_b5_owner,
    fragment_heap_copy_normalizes_large_structural_maps_to_direct_hamt_heads,
    fragment_heap_copy_preserves_aliases_and_numeric_payloads,
    fragment_heap_copy_preserves_exact_reference_shells_through_relocation,
    fragment_heap_copy_preserves_native_record_metadata_values_and_aliases,
    fragment_heap_copy_preserves_vm_local_identity_semantics_and_aliases,
    fragment_heap_copy_rejection_preserves_destination_and_retires_source,
    fragment_heap_copy_rejects_duplicate_structural_map_keys_before_publication,
    fragment_heap_copy_resource_aliases_share_one_fresh_cold_slot,
    fragment_heap_copy_resource_faults_preserve_inhabited_owner_and_source,
    fragment_heap_copy_resource_import_has_exact_inhabited_layout_delta,
    fragment_heap_copy_resource_magic_order_preserves_exact_descriptor_density,
    fragment_heap_copy_resource_receiver_loss_preserves_external_alias,
    fragment_heap_copy_structural_map_faults_are_failure_atomic,
    fragment_heap_copy_success_and_cancellation_retire_exactly_once,
    fragment_heap_copy_two_resource_record_slot_faults_retire_both_clones,
    fragment_heap_copy_uses_full_segment_and_offset_loci,
    fragment_heap_copy_writable_and_repacked_charges_survive_grow_and_collect,
    native_record_copy_binding_rejection_and_receiver_loss_retire_source,
};

use core::cell::Cell;
use core::marker::PhantomData;
use core::mem::{align_of, align_of_val, size_of, size_of_val};
use core::num::NonZeroU64;
use std::sync::Weak;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use erly_etf::Term as EtfTerm;
use erly_symbols::{Atom, NodeName};
use proptest::prelude::*;

use super::super::super::persistent_map::{PersistentRoot, PortableImmediate};
use super::super::super::{
    FragmentObjectShape, FragmentReferenceKind, FragmentRootShape, FragmentVmDomain,
    FragmentVmOwner, ObjectKind, SegmentId, TermPublicationPhase, WordCount, WordOffset,
    execution_word_proof,
};
use super::*;

fn semantic_graph(plan: &PreparedTermBuildPlan) -> &GraphTermBuildPlan {
    let TermBuildPlanRecipe::Graph(graph) = &plan.recipe else {
        panic!("the constructed graph must retain its graph recipe");
    };
    graph
}

fn prepared_graph(plan: &PreparedTermBuild) -> &PreparedGraphTermBuild {
    let PreparedTermBuildRecipe::Graph(graph) = &plan.recipe else {
        panic!("the constructed graph must retain its prepared graph recipe");
    };
    graph
}

fn prepared_graph_mut(plan: &mut PreparedTermBuild) -> &mut PreparedGraphTermBuild {
    let PreparedTermBuildRecipe::Graph(graph) = &mut plan.recipe else {
        panic!("the constructed graph must retain its prepared graph recipe");
    };
    graph
}

fn builder_graph<'a, 'build>(builder: &'a TermBuilder<'build>) -> &'a GraphTermBuilder<'build> {
    let TermBuilderState::Graph(graph) = &builder.state else {
        panic!("the constructed graph must retain its builder graph");
    };
    graph
}

fn builder_counts(builder: &TermBuilder<'_>) -> (usize, usize) {
    match &builder.state {
        TermBuilderState::Empty { .. } => (0, 0),
        TermBuilderState::Leaf { plan, .. } => {
            (1, usize::from(matches!(&plan.leaf, TermBuildLeaf::Cold(_))))
        }
        TermBuilderState::Graph(graph) => (graph.values.len(), graph.nodes.len()),
    }
}
use crate::atom_registry;
use crate::external_manifest::{ExternalManifestDomain, ExternalManifestVmOwner};
use crate::otp_hamt::MapKeyHash64;
use crate::{
    ExternalNodeLease, FragmentStorageWord, ModuleLiteralInput, NodeIdentityReservation, OwnedTerm,
    OwnedTermCohort, OwnedTermVisitEvent, OwnedTermVisitFailure, OwnedTermVisitor, Pid, Port,
    VmIdentityDomain, VmIdentityRuntimeOwner,
};

impl RegionSetOwner {
    fn detach_fragment_root_batch_for_test(
        &mut self,
        lease: &SchedulerTermLease,
        roots: &[ExecutionWord],
    ) -> RegionSetFragmentDetachStep<RegionSetFragmentDetachCommit> {
        let mut retirement = None;
        let step = self.detach_fragment_root_batch(lease, roots, &mut retirement);
        if let Some(cancellation) = retirement
            && let Err(payload) = cancellation.retire()
        {
            std::panic::resume_unwind(payload);
        }
        step
    }
}

// Complete the runtime publisher's literal-admission step for accepted test
// bindings. Consuming an unpublished mutation alone does not enable borrowing.
fn publish_persistent_term_mutation(
    mutation: crate::execution_word::persistent_term_store::ResidentPersistentTermMutation,
) -> crate::ResidentPersistentTermStoreVersion {
    if let Some(area) = mutation.candidate_literal_area() {
        area.enable_admission().unwrap();
    }
    mutation
        .into_version()
        .expect("the fixture changes the table")
}

fn assert_heap_stock_matches_census(owner: &RegionSetOwner) {
    let census = collection::semantic_heap_observation(owner, None, None, None)
        .expect("the fixture retains qualified semantic extents")
        .0;
    assert_eq!(owner.heap_word_observation(), census);
}

struct ClaTestCarrier {
    span: Option<RegionSetLiteralAreaFragmentSpan>,
    words: usize,
    refuse_copy_preparation: bool,
}

struct ClaTestCarriers(Vec<ClaTestCarrier>);

impl RegionSetLiteralMessageCarrierSource for ClaTestCarriers {
    fn carrier(
        &self,
        payload_root: usize,
    ) -> Option<(Option<&RegionSetLiteralAreaFragmentSpan>, usize)> {
        let carrier = self.0.get(payload_root)?;
        Some((carrier.span.as_ref(), carrier.words))
    }

    fn prepare_copy_words(
        &mut self,
        payload_root: usize,
        added_words: usize,
    ) -> Result<usize, RegionSetTermBuildRejection> {
        let carrier = self
            .0
            .get(payload_root)
            .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        if carrier.refuse_copy_preparation {
            return Err(RegionSetTermBuildRejection::Allocation);
        }
        carrier
            .words
            .checked_add(added_words)
            .ok_or(RegionSetTermBuildRejection::Capacity)
    }

    fn publish_copy(
        &mut self,
        payload_root: usize,
        combined: RegionSetLiteralAreaFragmentSpan,
        total_words: usize,
    ) {
        let carrier = &mut self.0[payload_root];
        carrier.span = Some(combined);
        carrier.words = total_words;
    }
}

#[test]
fn committed_heap_stock_tracks_float_direct_append_and_minor_promotion() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: direct_input_with_capacity(0, 8, DirectStartShape::Boxed),
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            descriptor_capacity: 4,
        },
    )
    .unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let value = builder.float(3.5)?;
        builder.select_result(value)
    })
    .unwrap()
    .prepare_same_vm_process_term_build_with_transient_pins(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        0,
        0,
    )
    .unwrap();
    let float = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap()
        .exported_root;
    assert_eq!(owner.heap_word_observation().young_words, 2);
    assert_heap_stock_matches_census(&owner);

    let appended = append_snapshot_cons_for_test(
        &mut owner,
        &[float],
        0,
        ExecutionWord::small(9).unwrap(),
        RegionSetFragmentInstallVHeapBase::default(),
    )
    .expect("the reserved direct tail fits")
    .exported_root;
    assert_eq!(owner.heap_word_observation().young_words, 4);
    assert_heap_stock_matches_census(&owner);

    let full = owner
        .collect_stopped_for(
            &domain.lease,
            Box::new([appended]),
            B5CollectionMode::Full,
            None,
        )
        .ok()
        .expect("the retained direct and cold graph survives Full");
    owner = full.owner;
    let minor = owner
        .collect_stopped_for(&domain.lease, full.roots, B5CollectionMode::Minor, None)
        .ok()
        .expect("the original survivors promote during Minor");
    owner = minor.owner;
    let observation = owner.heap_word_observation();
    assert_eq!((observation.young_words, observation.old_words), (0, 4));
    assert_heap_stock_matches_census(&owner);
}

#[test]
fn collection_preserves_native_record_charges_in_committed_stock() {
    let domain = Domain::new();
    for kind in [
        RegionSetCollectionKind::Minor,
        RegionSetCollectionKind::Full,
    ] {
        let mut owner = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young: FreshDirectInput::empty(),
                old: FreshDirectInput::empty(),
                resident_descriptors: vec![Some(native_record(1)), Some(native_record(1))]
                    .into_boxed_slice(),
                descriptor_capacity: 2,
            },
        )
        .unwrap();
        let core = owner.core.as_deref_mut().unwrap();
        core.cold[1].age = HeapObjectAge::Old;
        core.cold[1].placement = HeapObjectPlacement::Heap;
        core.rebuild_young_cold_slots();
        core.heap_word_stock.young_words -= 3;
        core.heap_word_stock.old_words += 3;
        assert_eq!(
            owner.heap_word_observation(),
            RegionSetHeapWordObservation {
                young_words: 3,
                old_words: 3,
                ..Default::default()
            }
        );
        assert_heap_stock_matches_census(&owner);

        let mut roots = [nil_word(), external_word(1), external_word(2)];
        let mut admitted = None;
        let mut marked = None;
        owner
            .compact_stopped_roots_with_admitted_layout(
                &domain.lease,
                kind,
                &mut roots,
                Some(RegionSetCollectionRootRange::new(1, 2)),
                |facts| {
                    admitted = Some(facts);
                    true
                },
                |facts| {
                    marked = Some(facts);
                    facts.destination_young_words
                },
            )
            .unwrap()
            .unwrap();

        let admitted = admitted.expect("the selected NativeRecord reaches admission");
        assert_eq!(admitted.young_heap_words_before, 3);
        assert_eq!(admitted.old_heap_words_before, 3);
        match kind {
            RegionSetCollectionKind::Minor => {
                assert_eq!(admitted.young_heap_words_after, 3);
                assert_eq!(admitted.old_heap_words_after, 3);
            }
            RegionSetCollectionKind::Full => {
                assert_eq!(admitted.young_heap_words_after, 6);
                assert_eq!(admitted.old_heap_words_after, 0);
            }
            RegionSetCollectionKind::Hibernate => unreachable!(),
        }
        let marked = marked.expect("the selected layout receives marked facts");
        assert_eq!(
            marked.heap_words_after,
            RegionSetHeapWordObservation {
                young_words: if kind == RegionSetCollectionKind::Full {
                    6
                } else {
                    3
                },
                young_fragment_words: 0,
                old_words: if kind == RegionSetCollectionKind::Minor {
                    3
                } else {
                    0
                },
                young_survivor_words: if kind == RegionSetCollectionKind::Full {
                    6
                } else {
                    3
                },
            }
        );
        assert_eq!(owner.heap_word_observation(), marked.heap_words_after);
        assert_heap_stock_matches_census(&owner);
        owner.close();
    }
}

trait AmbiguousIfSend<Marker> {
    fn proof() {}
}

impl<T: ?Sized> AmbiguousIfSend<()> for PhantomData<T> {}
impl<T: ?Sized + Send> AmbiguousIfSend<u8> for PhantomData<T> {}

trait AmbiguousIfSync<Marker> {
    fn proof() {}
}

impl<T: ?Sized> AmbiguousIfSync<()> for PhantomData<T> {}
impl<T: ?Sized + Sync> AmbiguousIfSync<u8> for PhantomData<T> {}

trait AmbiguousIfClone<Marker> {
    fn proof() {}
}

impl<T: ?Sized> AmbiguousIfClone<()> for PhantomData<T> {}
impl<T: Clone> AmbiguousIfClone<u8> for PhantomData<T> {}

fn module_literal_activation_identity() -> crate::ModuleLiteralActivationIdentity {
    crate::ModuleLiteralActivationIdentity::new(
        NonZeroU64::new(1).unwrap(),
        NonZeroU64::new(1).unwrap(),
    )
}

fn prepare_module_literal_batch(
    cohort: &crate::ActivatedModuleLiteralCohort,
    roles: &[usize],
    lease: &crate::SchedulerTermLease,
) -> crate::PreparedModuleLiteralValueBatch {
    let selections = roles
        .iter()
        .map(|role| {
            cohort
                .roles()
                .get(*role)
                .and_then(|role| cohort.select_role(role))
                .expect("the test role belongs to its activated cohort")
        })
        .collect();
    crate::ActivatedModuleLiteralSelection::prepare_same_vm_process_module_literal_batch_import(
        selections, lease,
    )
    .expect("the test cohort belongs to the destination VM")
}

struct TestNativeAllocation {
    bytes: Box<[u8]>,
    reference: Ref,
    drops: Arc<AtomicUsize>,
}

struct PanickingRetirementPayload {
    drops: Arc<AtomicUsize>,
}

struct TestResourcePayload {
    closed: AtomicBool,
    close_calls: Arc<AtomicUsize>,
    drops: Arc<AtomicUsize>,
    panic_payload_drops: Option<Arc<AtomicUsize>>,
}

struct TestMagicProgram {
    saves: Arc<AtomicUsize>,
    drops: Arc<AtomicUsize>,
    panic_payload_drops: Option<Arc<AtomicUsize>>,
}

impl Drop for TestMagicProgram {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::SeqCst);
        if let Some(payload_drops) = &self.panic_payload_drops {
            std::panic::panic_any(PanickingRetirementPayload {
                drops: Arc::clone(payload_drops),
            });
        }
    }
}

fn track_magic_save(
    opaque: &Arc<dyn std::any::Any + Send + Sync>,
    _reference: &Ref,
) -> Result<(), crate::MagicReferenceSaveError> {
    opaque
        .downcast_ref::<TestMagicProgram>()
        .expect("the test save hook retains its exact program")
        .saves
        .fetch_add(1, Ordering::SeqCst);
    Ok(())
}

impl crate::ErasedResource for TestResourcePayload {
    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    fn force_close(&self) {
        self.close_calls.fetch_add(1, Ordering::SeqCst);
        self.closed.store(true, Ordering::SeqCst);
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

impl Drop for TestResourcePayload {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::SeqCst);
        if let Some(payload_drops) = &self.panic_payload_drops {
            std::panic::panic_any(PanickingRetirementPayload {
                drops: Arc::clone(payload_drops),
            });
        }
    }
}

impl Drop for PanickingRetirementPayload {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::SeqCst);
        panic!("a contained retirement panic payload must be forgotten");
    }
}

struct PanickingNativeAllocation {
    bytes: Box<[u8]>,
    reference: Ref,
    drops: Arc<AtomicUsize>,
}

impl crate::NativeResourceAllocationManifest for PanickingNativeAllocation {
    fn orig_size_bytes(&self) -> usize {
        self.bytes.len()
    }

    fn reference(&self) -> &Ref {
        &self.reference
    }

    fn value_type_id(&self) -> std::any::TypeId {
        std::any::TypeId::of::<Self>()
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

impl Drop for PanickingNativeAllocation {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::SeqCst);
        std::panic::panic_any(DraftRecordDropPanicPayload);
    }
}

impl crate::NativeResourceAllocationManifest for TestNativeAllocation {
    fn orig_size_bytes(&self) -> usize {
        self.bytes.len()
    }

    fn reference(&self) -> &Ref {
        &self.reference
    }

    fn value_type_id(&self) -> std::any::TypeId {
        std::any::TypeId::of::<Self>()
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

impl Drop for TestNativeAllocation {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::SeqCst);
    }
}

fn native_binary_allocation(
    bytes: Vec<u8>,
    drops: Arc<AtomicUsize>,
) -> crate::NativeResourceAllocationLease {
    crate::NativeResourceAllocationLease::from_manifest(Arc::new(TestNativeAllocation {
        bytes: bytes.into_boxed_slice(),
        reference: Ref::external(
            erly_symbols::Ref::new(Atom::known("nonode@nohost"), 0, &[73, 0, 0])
                .expect("test reference"),
        ),
        drops,
    }))
}

fn native_binary_lease_from_allocation(
    allocation: crate::NativeResourceAllocationLease,
) -> NativeResourceBinaryLease {
    NativeResourceBinaryLease::from_selector(allocation, |manifest| {
        &manifest
            .as_any()
            .downcast_ref::<TestNativeAllocation>()
            .expect("test native allocation")
            .bytes
    })
}

fn native_binary_lease(bytes: Vec<u8>, drops: Arc<AtomicUsize>) -> NativeResourceBinaryLease {
    native_binary_lease_from_allocation(native_binary_allocation(bytes, drops))
}

fn panicking_native_binary_lease(drops: Arc<AtomicUsize>) -> NativeResourceBinaryLease {
    let allocation =
        crate::NativeResourceAllocationLease::from_manifest(Arc::new(PanickingNativeAllocation {
            bytes: vec![0x51; 1_024].into_boxed_slice(),
            reference: Ref::external(
                erly_symbols::Ref::new(Atom::known("nonode@nohost"), 0, &[74, 0, 0])
                    .expect("test reference"),
            ),
            drops,
        }));
    NativeResourceBinaryLease::from_selector(allocation, |manifest| {
        &manifest
            .as_any()
            .downcast_ref::<PanickingNativeAllocation>()
            .expect("panicking test allocation")
            .bytes
    })
}

struct Domain {
    vm: VmIdentityDomain,
    runtime_owner: Option<VmIdentityRuntimeOwner>,
    owner: crate::execution_word::term_domain::TermDomainOwner,
    lease: SchedulerTermLease,
}

impl Domain {
    fn new() -> Self {
        let vm = VmIdentityDomain::new();
        let runtime_owner = VmIdentityRuntimeOwner::new(vm.clone());
        let (owner, lease) = runtime_owner.claim_term_domain_owner().unwrap();
        Self {
            vm,
            runtime_owner: Some(runtime_owner),
            owner,
            lease,
        }
    }

    fn new_term_domain_in(vm: VmIdentityDomain) -> Self {
        let (owner, lease) =
            crate::execution_word::term_domain::TermDomainOwner::from_runtime_claim(vm.clone());
        Self {
            vm,
            runtime_owner: None,
            owner,
            lease,
        }
    }

    fn terminalize_vm(&mut self) {
        drop(self.runtime_owner.take());
    }
}

impl Drop for Domain {
    fn drop(&mut self) {
        self.owner.begin_close();
    }
}

struct HamtFragmentDomain {
    vm: VmIdentityDomain,
    _manifest_owner: ExternalManifestVmOwner,
    manifest_domain: ExternalManifestDomain,
    _fragment_owner: FragmentVmOwner,
    fragment_domain: FragmentVmDomain,
}

impl HamtFragmentDomain {
    fn new(vm: &VmIdentityDomain) -> Self {
        let (manifest_owner, manifest_domain) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
        let (fragment_owner, fragment_domain) =
            FragmentVmOwner::new(vm.clone(), manifest_domain.clone()).unwrap();
        Self {
            vm: vm.clone(),
            _manifest_owner: manifest_owner,
            manifest_domain,
            _fragment_owner: fragment_owner,
            fragment_domain,
        }
    }

    fn tuple_root(&self, values: &[i64]) -> (PersistentRoot, Weak<()>) {
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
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
        let extent = WordCount::new(u64::try_from(words.len()).unwrap()).unwrap();
        let structural = proof.structural_fragment_segment(
            segment,
            extent,
            words,
            vec![
                proof
                    .fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Tuple),
            ],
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
        let manifest = self.fragment_domain.empty_local_manifest().unwrap();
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

    fn fragment_tuple_from_words(
        &self,
        words: Vec<FragmentStorageWord>,
        shapes: Vec<(WordOffset, FragmentObjectShape)>,
    ) -> (PersistentRoot, Weak<()>) {
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let extent = WordCount::new(u64::try_from(words.len()).unwrap()).unwrap();
        let structural = proof.structural_fragment_segment(
            segment,
            extent,
            words,
            shapes
                .into_iter()
                .map(|(offset, shape)| proof.fragment_object_start(offset, shape))
                .collect(),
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
        let manifest = self.fragment_domain.empty_local_manifest().unwrap();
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

    fn leased_binary_root(
        &self,
        storage: BinaryStorage,
        kind: ObjectKind,
        bit_len: u64,
        bit_start: u64,
    ) -> PersistentRoot {
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let shape = match kind {
            ObjectKind::Binary => FragmentObjectShape::Binary,
            ObjectKind::BitBinary => FragmentObjectShape::BitBinary,
            _ => panic!("leased binary fixture needs a binary family"),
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
                proof.fragment_bigint_limb(BINARY_WINDOW_LEASED),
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
        let candidate = proof.fragment_storage_seal_candidate(vec![structural], vec![root]);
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
        PersistentRoot::from_fragment_group(group, 0).unwrap()
    }

    fn sealed_tuple(&self, values: &[i64]) -> (SealedUniqueFragment, Weak<()>) {
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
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
        let extent = WordCount::new(u64::try_from(words.len()).unwrap()).unwrap();
        let structural = proof.structural_fragment_segment(
            segment,
            extent,
            words,
            vec![
                proof
                    .fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Tuple),
            ],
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
        let manifest = self.fragment_domain.empty_local_manifest().unwrap();
        let sealed = self
            .fragment_domain
            .begin_local(storage, manifest)
            .unwrap()
            .seal()
            .unwrap();
        (sealed, weak)
    }

    fn sealed_flat_map(&self, pairs: &[(i64, i64)]) -> (SealedUniqueFragment, Weak<()>) {
        self.sealed_structural_map(FragmentObjectShape::FlatMap, pairs, 1)
    }

    fn sealed_hamt_map(&self, pairs: &[(i64, i64)]) -> (SealedUniqueFragment, Weak<()>) {
        self.sealed_structural_map(FragmentObjectShape::HamtMap, pairs, 1)
    }

    fn sealed_hamt_map_with_duplicate_roots(
        &self,
        pairs: &[(i64, i64)],
    ) -> (SealedUniqueFragment, Weak<()>) {
        self.sealed_structural_map(FragmentObjectShape::HamtMap, pairs, 2)
    }

    fn sealed_flat_map_with_map_key(
        &self,
        shape: FragmentObjectShape,
        inner: &[(i64, i64)],
        outer: &[(i64, i64)],
    ) -> (SealedUniqueFragment, Weak<()>) {
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let hash_source = PersistentMapStore::new_dynamic(self.vm.clone());
        let hashes = inner
            .iter()
            .map(|(key, _)| {
                hash_source
                    .map_update_hash_for_test(&persistent_small(*key))
                    .unwrap()
            })
            .collect::<Vec<_>>();
        let pair_order = (0..inner.len()).collect::<Vec<_>>();
        let layout =
            crate::execution_word::hamt_layout::build_hamt_route_layout(&hashes, &pair_order)
                .unwrap();
        let mut words = vec![proof.fragment_nil(); layout.physical_words];
        for (ordinal, child) in layout.children.iter().enumerate() {
            words[layout.head_offset + 3 + ordinal] =
                write_fragment_hamt_node(&proof, segment, inner, child, &mut words);
        }
        words[layout.head_offset] = proof
            .fragment_header(ObjectKind::HamtMap, (layout.children.len() + 2) as u64)
            .unwrap();
        words[layout.head_offset + 1] =
            FragmentStorageWord::from_region_set_scalar(u64::from(layout.bitmap));
        words[layout.head_offset + 2] =
            FragmentStorageWord::from_region_set_scalar(inner.len() as u64);
        let mut starts = layout
            .starts
            .iter()
            .map(|start| {
                let offset = WordOffset::new(start.offset as u64).unwrap();
                if start.private {
                    FragmentObjectStart::private_map_from_region_set_detach(offset, start.shape)
                } else {
                    proof.fragment_object_start(offset, start.shape)
                }
            })
            .collect::<Vec<_>>();

        let inner_offset = if shape == FragmentObjectShape::FlatMap {
            words.clear();
            starts.clear();
            starts.push(
                proof
                    .fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Tuple),
            );
            words.push(
                proof
                    .fragment_header(ObjectKind::Tuple, inner.len() as u64)
                    .unwrap(),
            );
            words.extend(
                inner
                    .iter()
                    .map(|(key, _)| proof.fragment_small(*key).unwrap()),
            );
            let offset = words.len();
            starts.push(proof.fragment_object_start(
                WordOffset::new(offset as u64).unwrap(),
                FragmentObjectShape::FlatMap,
            ));
            words.push(
                proof
                    .fragment_header(ObjectKind::FlatMap, inner.len() as u64 + 2)
                    .unwrap(),
            );
            words.push(FragmentStorageWord::from_region_set_scalar(
                inner.len() as u64
            ));
            words.push(proof.fragment_local(
                FragmentReferenceKind::Boxed,
                segment,
                WordOffset::new(0).unwrap(),
            ));
            words.extend(
                inner
                    .iter()
                    .map(|(_, value)| proof.fragment_small(*value).unwrap()),
            );
            offset
        } else {
            assert_eq!(shape, FragmentObjectShape::HamtMap);
            layout.head_offset
        };

        let pair_count = outer.len() + 1;
        let keys_offset = words.len();
        starts.push(proof.fragment_object_start(
            WordOffset::new(keys_offset as u64).unwrap(),
            FragmentObjectShape::Tuple,
        ));
        words.push(
            proof
                .fragment_header(ObjectKind::Tuple, pair_count as u64)
                .unwrap(),
        );
        words.extend(
            outer
                .iter()
                .map(|(key, _)| proof.fragment_small(*key).unwrap()),
        );
        words.push(proof.fragment_local(
            FragmentReferenceKind::Boxed,
            segment,
            WordOffset::new(inner_offset as u64).unwrap(),
        ));
        let root_offset = words.len();
        starts.push(proof.fragment_object_start(
            WordOffset::new(root_offset as u64).unwrap(),
            FragmentObjectShape::FlatMap,
        ));
        words.push(
            proof
                .fragment_header(ObjectKind::FlatMap, (pair_count + 2) as u64)
                .unwrap(),
        );
        words.push(FragmentStorageWord::from_region_set_scalar(
            pair_count as u64,
        ));
        words.push(proof.fragment_local(
            FragmentReferenceKind::Boxed,
            segment,
            WordOffset::new(keys_offset as u64).unwrap(),
        ));
        words.extend(
            outer
                .iter()
                .map(|(_, value)| proof.fragment_small(*value).unwrap()),
        );
        words.push(proof.fragment_small(777).unwrap());

        let structural = proof.structural_fragment_segment(
            segment,
            WordCount::new(words.len() as u64).unwrap(),
            words,
            starts,
        );
        let root = proof.fragment_root_location(
            FragmentRootShape::Boxed,
            segment,
            WordOffset::new(root_offset as u64).unwrap(),
        );
        let mut candidate = proof.fragment_storage_seal_candidate(vec![structural], vec![root]);
        let drop_probe = Arc::new(());
        let weak = Arc::downgrade(&drop_probe);
        candidate.install_drop_probe(drop_probe);
        let (storage, _) = candidate.seal().unwrap().into_parts();
        let sealed = self
            .fragment_domain
            .begin_local(
                storage,
                self.fragment_domain.empty_local_manifest().unwrap(),
            )
            .unwrap()
            .seal()
            .unwrap();
        (sealed, weak)
    }

    fn sealed_structural_map(
        &self,
        shape: FragmentObjectShape,
        pairs: &[(i64, i64)],
        root_count: usize,
    ) -> (SealedUniqueFragment, Weak<()>) {
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let kind = match shape {
            FragmentObjectShape::FlatMap => ObjectKind::FlatMap,
            FragmentObjectShape::HamtMap => ObjectKind::HamtMap,
            _ => panic!("structural map fixture requires a map shape"),
        };
        let mut starts = Vec::new();
        let mut words = Vec::new();
        let root_offset = if kind == ObjectKind::FlatMap {
            if !pairs.is_empty() {
                starts.push(proof.fragment_object_start(
                    WordOffset::new(0).unwrap(),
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
            let root_offset = words.len();
            words.push(
                proof
                    .fragment_header(
                        ObjectKind::FlatMap,
                        u64::try_from(pairs.len().checked_add(2).unwrap()).unwrap(),
                    )
                    .unwrap(),
            );
            words.push(FragmentStorageWord::from_region_set_scalar(
                u64::try_from(pairs.len()).unwrap(),
            ));
            words.push(if pairs.is_empty() {
                proof.fragment_empty_tuple()
            } else {
                proof.fragment_local(
                    FragmentReferenceKind::Boxed,
                    segment,
                    WordOffset::new(0).unwrap(),
                )
            });
            words.extend(
                pairs
                    .iter()
                    .map(|(_, value)| proof.fragment_small(*value).unwrap()),
            );
            starts.push(proof.fragment_object_start(
                WordOffset::new(u64::try_from(root_offset).unwrap()).unwrap(),
                FragmentObjectShape::FlatMap,
            ));
            root_offset
        } else {
            assert_eq!(kind, ObjectKind::HamtMap);
            let hash_source = PersistentMapStore::new_dynamic(self.vm.clone());
            let hashes = pairs
                .iter()
                .map(|(key, _)| {
                    hash_source
                        .map_update_hash_for_test(&persistent_small(*key))
                        .unwrap()
                })
                .collect::<Vec<_>>();
            let mut pair_order = (0..pairs.len()).collect::<Vec<_>>();
            pair_order.sort_by_key(|pair| pairs[*pair].0);
            let layout =
                crate::execution_word::hamt_layout::build_hamt_route_layout(&hashes, &pair_order)
                    .unwrap();
            words.resize(layout.physical_words, proof.fragment_nil());
            for (ordinal, child) in layout.children.iter().enumerate() {
                let child_word =
                    write_fragment_hamt_node(&proof, segment, pairs, child, &mut words);
                words[layout.head_offset + 3 + ordinal] = child_word;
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
                FragmentStorageWord::from_region_set_scalar(u64::try_from(pairs.len()).unwrap());
            starts.extend(layout.starts.iter().map(|start| {
                let offset = WordOffset::new(u64::try_from(start.offset).unwrap()).unwrap();
                if start.private {
                    FragmentObjectStart::private_map_from_region_set_detach(offset, start.shape)
                } else {
                    proof.fragment_object_start(offset, start.shape)
                }
            }));
            layout.head_offset
        };
        let structural = proof.structural_fragment_segment(
            segment,
            WordCount::new(u64::try_from(words.len()).unwrap()).unwrap(),
            words,
            starts,
        );
        let root = proof.fragment_root_location(
            FragmentRootShape::Boxed,
            segment,
            WordOffset::new(u64::try_from(root_offset).unwrap()).unwrap(),
        );
        let mut candidate =
            proof.fragment_storage_seal_candidate(vec![structural], vec![root; root_count]);
        let drop_probe = Arc::new(());
        let weak = Arc::downgrade(&drop_probe);
        candidate.install_drop_probe(drop_probe);
        let (storage, _) = candidate.seal().unwrap().into_parts();
        let manifest = self.fragment_domain.empty_local_manifest().unwrap();
        let sealed = self
            .fragment_domain
            .begin_local(storage, manifest)
            .unwrap()
            .seal()
            .unwrap();
        (sealed, weak)
    }

    fn sealed_fun_with_aliased_tuple(&self) -> (SealedUniqueFragment, Weak<()>) {
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let module = atom_registry::intern_atom(&Atom::known("b5_fragment_fun_module"));
        let function = atom_registry::intern_atom(&Atom::known("b5_fragment_fun_function"));
        let external_module =
            atom_registry::intern_atom(&Atom::known("b5_fragment_external_fun_module"));
        let external_function =
            atom_registry::intern_atom(&Atom::known("b5_fragment_external_fun_function"));
        let tuple = proof.fragment_local(
            FragmentReferenceKind::Boxed,
            segment,
            WordOffset::new(17).unwrap(),
        );
        let structural = proof.structural_fragment_segment(
            segment,
            WordCount::new(35).unwrap(),
            vec![
                proof.fragment_header(ObjectKind::Fun, 16).unwrap(),
                proof.fragment_bigint_limb(0),
                proof.fragment_atom(module.index()).unwrap(),
                proof.fragment_atom(function.index()).unwrap(),
                proof.fragment_bigint_limb(2),
                proof.fragment_bigint_limb(17),
                proof.fragment_bigint_limb(3),
                proof.fragment_bigint_limb(u64::from((-8_i32) as u32)),
                proof.fragment_bigint_limb(91),
                proof.fragment_bigint_limb(1),
                proof.fragment_bigint_limb(0x0706_0504_0302_0100),
                proof.fragment_bigint_limb(0x0f0e_0d0c_0b0a_0908),
                proof.fragment_bigint_limb(1),
                proof.fragment_bigint_limb(0),
                proof.fragment_bigint_limb(0),
                tuple,
                tuple,
                proof.fragment_header(ObjectKind::Tuple, 2).unwrap(),
                proof.fragment_small(41).unwrap(),
                proof.fragment_small(43).unwrap(),
                proof.fragment_header(ObjectKind::Fun, 14).unwrap(),
                proof.fragment_bigint_limb(1),
                proof.fragment_atom(external_module.index()).unwrap(),
                proof.fragment_atom(external_function.index()).unwrap(),
                proof.fragment_bigint_limb(300),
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
            ],
            vec![
                proof.fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Fun),
                proof.fragment_object_start(
                    WordOffset::new(17).unwrap(),
                    FragmentObjectShape::Tuple,
                ),
                proof.fragment_object_start(WordOffset::new(20).unwrap(), FragmentObjectShape::Fun),
            ],
        );
        let roots = [0, 20]
            .into_iter()
            .map(|offset| {
                proof.fragment_root_location(
                    FragmentRootShape::Boxed,
                    segment,
                    WordOffset::new(offset).unwrap(),
                )
            })
            .collect();
        let mut candidate = proof.fragment_storage_seal_candidate(vec![structural], roots);
        let drop_probe = Arc::new(());
        let weak = Arc::downgrade(&drop_probe);
        candidate.install_drop_probe(drop_probe);
        let (storage, _) = candidate.seal().unwrap().into_parts();
        let sealed = self
            .fragment_domain
            .begin_local(
                storage,
                self.fragment_domain.empty_local_manifest().unwrap(),
            )
            .unwrap()
            .seal()
            .unwrap();
        (sealed, weak)
    }

    fn sealed_nested_fun_chain(&self, depth: usize) -> (SealedUniqueFragment, Weak<()>) {
        assert!(depth > 0);
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let module = atom_registry::intern_atom(&Atom::known("b5_deep_fun_module"));
        let function = atom_registry::intern_atom(&Atom::known("b5_deep_fun_function"));
        let words_per_fun = 16;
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
        let structural = proof.structural_fragment_segment(
            segment,
            WordCount::new(u64::try_from(words.len()).unwrap()).unwrap(),
            words,
            starts,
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
        let sealed = self
            .fragment_domain
            .begin_local(
                storage,
                self.fragment_domain.empty_local_manifest().unwrap(),
            )
            .unwrap()
            .seal()
            .unwrap();
        (sealed, weak)
    }

    fn sealed_nested_structural_map_chain(
        &self,
        shape: FragmentObjectShape,
        depth: usize,
    ) -> (SealedUniqueFragment, Weak<()>) {
        assert!(depth > 0);
        let kind = match shape {
            FragmentObjectShape::FlatMap => ObjectKind::FlatMap,
            FragmentObjectShape::HamtMap => ObjectKind::HamtMap,
            _ => panic!("nested structural-map fixture requires a map shape"),
        };
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let hamt_layout = if kind == ObjectKind::HamtMap {
            let hash_source = PersistentMapStore::new_dynamic(self.vm.clone());
            let hash = hash_source
                .map_update_hash_for_test(&persistent_small(0))
                .unwrap();
            Some(
                crate::execution_word::hamt_layout::build_hamt_route_layout(&[hash], &[0]).unwrap(),
            )
        } else {
            None
        };
        let words_per_map = hamt_layout
            .as_ref()
            .map_or(6, |layout| layout.physical_words);
        let mut words = Vec::with_capacity(depth * words_per_map);
        let mut starts = Vec::with_capacity(depth * 2);
        for index in 0..depth {
            let offset = index * words_per_map;
            if kind == ObjectKind::FlatMap {
                let map_offset = offset + 2;
                starts.push(proof.fragment_object_start(
                    WordOffset::new(u64::try_from(offset).unwrap()).unwrap(),
                    FragmentObjectShape::Tuple,
                ));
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
                ]);
                if index + 1 == depth {
                    words.push(proof.fragment_small(91).unwrap());
                } else {
                    words.push(
                        proof.fragment_local(
                            FragmentReferenceKind::Boxed,
                            segment,
                            WordOffset::new(u64::try_from(map_offset + words_per_map).unwrap())
                                .unwrap(),
                        ),
                    );
                }
            } else {
                let layout = hamt_layout.as_ref().unwrap();
                let leaf_offset = match layout.children.first().unwrap() {
                    crate::execution_word::hamt_layout::HamtRouteNode::Leaf { offset, .. } => {
                        *offset
                    }
                    _ => unreachable!("one map pair has one leaf child"),
                };
                let leaf_offset = offset + leaf_offset;
                let head_offset = offset + layout.head_offset;
                starts.push(FragmentObjectStart::private_map_from_region_set_detach(
                    WordOffset::new(u64::try_from(leaf_offset).unwrap()).unwrap(),
                    FragmentObjectShape::Cons,
                ));
                starts.push(proof.fragment_object_start(
                    WordOffset::new(u64::try_from(head_offset).unwrap()).unwrap(),
                    shape,
                ));
                words.resize(offset + words_per_map, proof.fragment_nil());
                words[leaf_offset] = proof.fragment_small(0).unwrap();
                words[leaf_offset + 1] = if index + 1 == depth {
                    proof.fragment_small(91).unwrap()
                } else {
                    proof.fragment_local(
                        FragmentReferenceKind::Boxed,
                        segment,
                        WordOffset::new(
                            u64::try_from((index + 1) * words_per_map + layout.head_offset)
                                .unwrap(),
                        )
                        .unwrap(),
                    )
                };
                words[head_offset] = proof
                    .fragment_header(kind, u64::try_from(layout.children.len() + 2).unwrap())
                    .unwrap();
                words[head_offset + 1] =
                    FragmentStorageWord::from_region_set_scalar(u64::from(layout.bitmap));
                words[head_offset + 2] = FragmentStorageWord::from_region_set_scalar(1);
                words[head_offset + 3] = proof.fragment_local(
                    FragmentReferenceKind::Cons,
                    segment,
                    WordOffset::new(u64::try_from(leaf_offset).unwrap()).unwrap(),
                );
            }
        }
        let structural = proof.structural_fragment_segment(
            segment,
            WordCount::new(u64::try_from(words.len()).unwrap()).unwrap(),
            words,
            starts,
        );
        let root_offset = if kind == ObjectKind::FlatMap {
            2
        } else {
            hamt_layout.as_ref().unwrap().head_offset
        };
        let root = proof.fragment_root_location(
            FragmentRootShape::Boxed,
            segment,
            WordOffset::new(u64::try_from(root_offset).unwrap()).unwrap(),
        );
        let mut candidate = proof.fragment_storage_seal_candidate(vec![structural], vec![root]);
        let drop_probe = Arc::new(());
        let weak = Arc::downgrade(&drop_probe);
        candidate.install_drop_probe(drop_probe);
        let (storage, _) = candidate.seal().unwrap().into_parts();
        let sealed = self
            .fragment_domain
            .begin_local(
                storage,
                self.fragment_domain.empty_local_manifest().unwrap(),
            )
            .unwrap()
            .seal()
            .unwrap();
        (sealed, weak)
    }

    fn sealed_inline_binary(
        &self,
        kind: ObjectKind,
        bit_len: u64,
        data: &[u64],
    ) -> SealedUniqueFragment {
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let shape = match kind {
            ObjectKind::Binary => FragmentObjectShape::Binary,
            ObjectKind::BitBinary => FragmentObjectShape::BitBinary,
            _ => panic!("an inline binary fixture needs a binary family"),
        };
        let mut words = vec![
            proof
                .fragment_header(kind, u64::try_from(2 + data.len()).unwrap())
                .unwrap(),
            proof.fragment_bigint_limb(BINARY_WINDOW_INLINE),
            proof.fragment_bigint_limb(bit_len),
        ];
        words.extend(
            data.iter()
                .copied()
                .map(|word| proof.fragment_bigint_limb(word)),
        );
        let structural = proof.structural_fragment_segment(
            segment,
            WordCount::new(words.len() as u64).unwrap(),
            words,
            vec![proof.fragment_object_start(WordOffset::new(0).unwrap(), shape)],
        );
        let root = proof.fragment_root_location(
            FragmentRootShape::Boxed,
            segment,
            WordOffset::new(0).unwrap(),
        );
        let candidate = proof.fragment_storage_seal_candidate(vec![structural], vec![root]);
        let (storage, _) = candidate.seal().unwrap().into_parts();
        self.fragment_domain
            .begin_local(
                storage,
                self.fragment_domain.empty_local_manifest().unwrap(),
            )
            .unwrap()
            .seal()
            .unwrap()
    }

    fn sealed_resource(&self, resource: ResourceRef, root_aliases: usize) -> SealedUniqueFragment {
        assert!(root_aliases > 0);
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let source = self
            .fragment_domain
            .begin_resource_source(resource)
            .unwrap_or_else(|_| panic!("fixture Resource owner must capture"));
        let mut manifest = self.fragment_domain.begin_manifest().unwrap();
        let id = manifest
            .acquire_resource(&source, segment, WordOffset::new(1).unwrap())
            .unwrap();
        drop(source);
        let structural =
            proof.structural_fragment_segment(
                segment,
                WordCount::new(2).unwrap(),
                vec![
                    proof.fragment_header(ObjectKind::Resource, 1).unwrap(),
                    proof.fragment_lease_id(id.get()).unwrap(),
                ],
                vec![proof.fragment_object_start(
                    WordOffset::new(0).unwrap(),
                    FragmentObjectShape::Resource,
                )],
            );
        let root = proof.fragment_root_location(
            FragmentRootShape::Boxed,
            segment,
            WordOffset::new(0).unwrap(),
        );
        let candidate =
            proof.fragment_storage_seal_candidate(vec![structural], vec![root; root_aliases]);
        let (storage, _) = candidate.seal().unwrap().into_parts();
        self.fragment_domain
            .begin_local(storage, manifest.seal())
            .unwrap()
            .seal()
            .unwrap()
    }

    fn sealed_two_resources(&self, resource: ResourceRef) -> SealedUniqueFragment {
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let source = self
            .fragment_domain
            .begin_resource_source(resource)
            .unwrap_or_else(|_| panic!("fixture Resource owner must capture"));
        let mut manifest = self.fragment_domain.begin_manifest().unwrap();
        let first_id = manifest
            .acquire_resource(&source, segment, WordOffset::new(1).unwrap())
            .unwrap();
        let second_id = manifest
            .acquire_resource(&source, segment, WordOffset::new(3).unwrap())
            .unwrap();
        drop(source);
        let words = [first_id, second_id]
            .into_iter()
            .flat_map(|id| {
                [
                    proof.fragment_header(ObjectKind::Resource, 1).unwrap(),
                    proof.fragment_lease_id(id.get()).unwrap(),
                ]
            })
            .collect();
        let structural = proof.structural_fragment_segment(
            segment,
            WordCount::new(4).unwrap(),
            words,
            vec![
                proof.fragment_object_start(
                    WordOffset::new(0).unwrap(),
                    FragmentObjectShape::Resource,
                ),
                proof.fragment_object_start(
                    WordOffset::new(2).unwrap(),
                    FragmentObjectShape::Resource,
                ),
            ],
        );
        let roots = [0, 2]
            .map(|offset| {
                proof.fragment_root_location(
                    FragmentRootShape::Boxed,
                    segment,
                    WordOffset::new(offset).unwrap(),
                )
            })
            .into();
        let candidate = proof.fragment_storage_seal_candidate(vec![structural], roots);
        let (storage, _) = candidate.seal().unwrap().into_parts();
        self.fragment_domain
            .begin_local(storage, manifest.seal())
            .unwrap()
            .seal()
            .unwrap()
    }

    fn sealed_magic(
        &self,
        identity: Ref,
        payload: MagicPayload,
        root_aliases: usize,
    ) -> SealedUniqueFragment {
        assert!(root_aliases > 0);
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let source = self
            .fragment_domain
            .begin_magic_source(identity, payload)
            .unwrap_or_else(|_| panic!("fixture MagicRef owner must capture"));
        let mut manifest = self.fragment_domain.begin_manifest().unwrap();
        let id = manifest
            .acquire_magic(&source, segment, WordOffset::new(1).unwrap())
            .unwrap();
        drop(source);
        let structural =
            proof.structural_fragment_segment(
                segment,
                WordCount::new(2).unwrap(),
                vec![
                    proof.fragment_header(ObjectKind::MagicRef, 1).unwrap(),
                    proof.fragment_lease_id(id.get()).unwrap(),
                ],
                vec![proof.fragment_object_start(
                    WordOffset::new(0).unwrap(),
                    FragmentObjectShape::MagicRef,
                )],
            );
        let root = proof.fragment_root_location(
            FragmentRootShape::Boxed,
            segment,
            WordOffset::new(0).unwrap(),
        );
        let candidate =
            proof.fragment_storage_seal_candidate(vec![structural], vec![root; root_aliases]);
        let (storage, _) = candidate.seal().unwrap().into_parts();
        self.fragment_domain
            .begin_local(storage, manifest.seal())
            .unwrap()
            .seal()
            .unwrap()
    }

    fn sealed_flat_map_with_magic(
        &self,
        identity: Ref,
        payload: MagicPayload,
        magic_is_key: bool,
    ) -> (SealedUniqueFragment, Weak<()>) {
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let source = self
            .fragment_domain
            .begin_magic_source(identity, payload)
            .unwrap_or_else(|_| panic!("fixture MagicRef owner must capture"));
        let mut manifest = self.fragment_domain.begin_manifest().unwrap();
        let id = manifest
            .acquire_magic(&source, segment, WordOffset::new(7).unwrap())
            .unwrap();
        drop(source);
        let magic = proof.fragment_local(
            FragmentReferenceKind::Boxed,
            segment,
            WordOffset::new(6).unwrap(),
        );
        let small = proof.fragment_small(1).unwrap();
        let structural = proof.structural_fragment_segment(
            segment,
            WordCount::new(8).unwrap(),
            vec![
                proof.fragment_header(ObjectKind::Tuple, 1).unwrap(),
                if magic_is_key { magic } else { small },
                proof.fragment_header(ObjectKind::FlatMap, 3).unwrap(),
                FragmentStorageWord::from_region_set_scalar(1),
                proof.fragment_local(
                    FragmentReferenceKind::Boxed,
                    segment,
                    WordOffset::new(0).unwrap(),
                ),
                if magic_is_key { small } else { magic },
                proof.fragment_header(ObjectKind::MagicRef, 1).unwrap(),
                proof.fragment_lease_id(id.get()).unwrap(),
            ],
            vec![
                proof
                    .fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Tuple),
                proof.fragment_object_start(
                    WordOffset::new(2).unwrap(),
                    FragmentObjectShape::FlatMap,
                ),
                proof.fragment_object_start(
                    WordOffset::new(6).unwrap(),
                    FragmentObjectShape::MagicRef,
                ),
            ],
        );
        let root = proof.fragment_root_location(
            FragmentRootShape::Boxed,
            segment,
            WordOffset::new(2).unwrap(),
        );
        let mut candidate = proof.fragment_storage_seal_candidate(vec![structural], vec![root]);
        let drop_probe = Arc::new(());
        let weak = Arc::downgrade(&drop_probe);
        candidate.install_drop_probe(drop_probe);
        let (storage, _) = candidate.seal().unwrap().into_parts();
        let sealed = self
            .fragment_domain
            .begin_local(storage, manifest.seal())
            .unwrap()
            .seal()
            .unwrap();
        (sealed, weak)
    }

    fn sealed_two_magic(&self, identity: Ref, payload: MagicPayload) -> SealedUniqueFragment {
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let source = self
            .fragment_domain
            .begin_magic_source(identity, payload)
            .unwrap_or_else(|_| panic!("fixture MagicRef owner must capture"));
        let mut manifest = self.fragment_domain.begin_manifest().unwrap();
        let first_id = manifest
            .acquire_magic(&source, segment, WordOffset::new(1).unwrap())
            .unwrap();
        let second_id = manifest
            .acquire_magic(&source, segment, WordOffset::new(3).unwrap())
            .unwrap();
        drop(source);
        let words = [first_id, second_id]
            .into_iter()
            .flat_map(|id| {
                [
                    proof.fragment_header(ObjectKind::MagicRef, 1).unwrap(),
                    proof.fragment_lease_id(id.get()).unwrap(),
                ]
            })
            .collect();
        let structural = proof.structural_fragment_segment(
            segment,
            WordCount::new(4).unwrap(),
            words,
            vec![
                proof.fragment_object_start(
                    WordOffset::new(0).unwrap(),
                    FragmentObjectShape::MagicRef,
                ),
                proof.fragment_object_start(
                    WordOffset::new(2).unwrap(),
                    FragmentObjectShape::MagicRef,
                ),
            ],
        );
        let roots = [0, 2]
            .map(|offset| {
                proof.fragment_root_location(
                    FragmentRootShape::Boxed,
                    segment,
                    WordOffset::new(offset).unwrap(),
                )
            })
            .into();
        let candidate = proof.fragment_storage_seal_candidate(vec![structural], roots);
        let (storage, _) = candidate.seal().unwrap().into_parts();
        self.fragment_domain
            .begin_local(storage, manifest.seal())
            .unwrap()
            .seal()
            .unwrap()
    }

    fn sealed_resource_magic(
        &self,
        resource: ResourceRef,
        identity: Ref,
        payload: MagicPayload,
        magic_entry_first: bool,
    ) -> SealedUniqueFragment {
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let resource_source = self
            .fragment_domain
            .begin_resource_source(resource)
            .unwrap_or_else(|_| panic!("fixture Resource owner must capture"));
        let magic_source = self
            .fragment_domain
            .begin_magic_source(identity, payload)
            .unwrap_or_else(|_| panic!("fixture MagicRef owner must capture"));
        let mut manifest = self.fragment_domain.begin_manifest().unwrap();
        let (resource_id, magic_id) = if magic_entry_first {
            let magic_id = manifest
                .acquire_magic(&magic_source, segment, WordOffset::new(1).unwrap())
                .unwrap();
            let resource_id = manifest
                .acquire_resource(&resource_source, segment, WordOffset::new(3).unwrap())
                .unwrap();
            (resource_id, magic_id)
        } else {
            let resource_id = manifest
                .acquire_resource(&resource_source, segment, WordOffset::new(1).unwrap())
                .unwrap();
            let magic_id = manifest
                .acquire_magic(&magic_source, segment, WordOffset::new(3).unwrap())
                .unwrap();
            (resource_id, magic_id)
        };
        drop(resource_source);
        drop(magic_source);
        let resource_words = [
            proof.fragment_header(ObjectKind::Resource, 1).unwrap(),
            proof.fragment_lease_id(resource_id.get()).unwrap(),
        ];
        let magic_words = [
            proof.fragment_header(ObjectKind::MagicRef, 1).unwrap(),
            proof.fragment_lease_id(magic_id.get()).unwrap(),
        ];
        let (words, shapes) = if magic_entry_first {
            (
                [magic_words, resource_words].concat(),
                [FragmentObjectShape::MagicRef, FragmentObjectShape::Resource],
            )
        } else {
            (
                [resource_words, magic_words].concat(),
                [FragmentObjectShape::Resource, FragmentObjectShape::MagicRef],
            )
        };
        let structural = proof.structural_fragment_segment(
            segment,
            WordCount::new(4).unwrap(),
            words,
            vec![
                proof.fragment_object_start(WordOffset::new(0).unwrap(), shapes[0]),
                proof.fragment_object_start(WordOffset::new(2).unwrap(), shapes[1]),
            ],
        );
        let roots = [0, 2]
            .map(|offset| {
                proof.fragment_root_location(
                    FragmentRootShape::Boxed,
                    segment,
                    WordOffset::new(offset).unwrap(),
                )
            })
            .into();
        let candidate = proof.fragment_storage_seal_candidate(vec![structural], roots);
        let (storage, _) = candidate.seal().unwrap().into_parts();
        self.fragment_domain
            .begin_local(storage, manifest.seal())
            .unwrap()
            .seal()
            .unwrap()
    }

    fn sealed_many_magic(
        &self,
        identity: Ref,
        payload: MagicPayload,
        count: usize,
    ) -> SealedUniqueFragment {
        assert!(count > 0);
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let source = self
            .fragment_domain
            .begin_magic_source(identity, payload)
            .unwrap_or_else(|_| panic!("fixture MagicRef owner must capture"));
        let mut manifest = self.fragment_domain.begin_manifest().unwrap();
        let tuple_words = 1 + count;
        let mut words = Vec::new();
        words.push(
            proof
                .fragment_header(ObjectKind::Tuple, count as u64)
                .unwrap(),
        );
        for index in 0..count {
            let object_offset = tuple_words + index * 2;
            words.push(proof.fragment_local(
                crate::execution_word::FragmentReferenceKind::Boxed,
                segment,
                WordOffset::new(object_offset as u64).unwrap(),
            ));
        }
        let mut starts = vec![
            proof.fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Tuple),
        ];
        for index in 0..count {
            let object_offset = tuple_words + index * 2;
            let id = manifest
                .acquire_magic(
                    &source,
                    segment,
                    WordOffset::new((object_offset + 1) as u64).unwrap(),
                )
                .unwrap();
            starts.push(proof.fragment_object_start(
                WordOffset::new(object_offset as u64).unwrap(),
                FragmentObjectShape::MagicRef,
            ));
            words.extend([
                proof.fragment_header(ObjectKind::MagicRef, 1).unwrap(),
                proof.fragment_lease_id(id.get()).unwrap(),
            ]);
        }
        drop(source);
        let structural = proof.structural_fragment_segment(
            segment,
            WordCount::new(words.len() as u64).unwrap(),
            words,
            starts,
        );
        let root = proof.fragment_root_location(
            FragmentRootShape::Boxed,
            segment,
            WordOffset::new(0).unwrap(),
        );
        let candidate = proof.fragment_storage_seal_candidate(vec![structural], vec![root]);
        let (storage, _) = candidate.seal().unwrap().into_parts();
        self.fragment_domain
            .begin_local(storage, manifest.seal())
            .unwrap()
            .seal()
            .unwrap()
    }

    fn sealed_many_resources(&self, resource: ResourceRef, count: usize) -> SealedUniqueFragment {
        assert!(count > 0);
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let source = self
            .fragment_domain
            .begin_resource_source(resource)
            .unwrap_or_else(|_| panic!("fixture Resource owner must capture"));
        let mut manifest = self.fragment_domain.begin_manifest().unwrap();
        let tuple_words = 1 + count;
        let mut words = Vec::new();
        words.push(
            proof
                .fragment_header(ObjectKind::Tuple, count as u64)
                .unwrap(),
        );
        for index in 0..count {
            let object_offset = tuple_words + index * 2;
            words.push(proof.fragment_local(
                crate::execution_word::FragmentReferenceKind::Boxed,
                segment,
                WordOffset::new(object_offset as u64).unwrap(),
            ));
        }
        let mut starts = vec![
            proof.fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Tuple),
        ];
        for index in 0..count {
            let object_offset = tuple_words + index * 2;
            let id = manifest
                .acquire_resource(
                    &source,
                    segment,
                    WordOffset::new((object_offset + 1) as u64).unwrap(),
                )
                .unwrap();
            starts.push(proof.fragment_object_start(
                WordOffset::new(object_offset as u64).unwrap(),
                FragmentObjectShape::Resource,
            ));
            words.extend([
                proof.fragment_header(ObjectKind::Resource, 1).unwrap(),
                proof.fragment_lease_id(id.get()).unwrap(),
            ]);
        }
        drop(source);
        let structural = proof.structural_fragment_segment(
            segment,
            WordCount::new(words.len() as u64).unwrap(),
            words,
            starts,
        );
        let root = proof.fragment_root_location(
            FragmentRootShape::Boxed,
            segment,
            WordOffset::new(0).unwrap(),
        );
        let candidate = proof.fragment_storage_seal_candidate(vec![structural], vec![root]);
        let (storage, _) = candidate.seal().unwrap().into_parts();
        self.fragment_domain
            .begin_local(storage, manifest.seal())
            .unwrap()
            .seal()
            .unwrap()
    }

    fn sealed_mixed_binary_resource(
        &self,
        storage: BinaryStorage,
        resource: ResourceRef,
        resource_entry_first: bool,
    ) -> SealedUniqueFragment {
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let binary_source = self
            .fragment_domain
            .begin_binary_source(storage)
            .unwrap_or_else(|_| panic!("fixture binary owner must capture"));
        let resource_source = self
            .fragment_domain
            .begin_resource_source(resource)
            .unwrap_or_else(|_| panic!("fixture Resource owner must capture"));
        let mut manifest = self.fragment_domain.begin_manifest().unwrap();
        let (binary_id, resource_id) = if resource_entry_first {
            let resource_id = manifest
                .acquire_resource(&resource_source, segment, WordOffset::new(6).unwrap())
                .unwrap();
            let binary_id = manifest
                .acquire(&binary_source, segment, WordOffset::new(4).unwrap())
                .unwrap();
            (binary_id, resource_id)
        } else {
            let binary_id = manifest
                .acquire(&binary_source, segment, WordOffset::new(4).unwrap())
                .unwrap();
            let resource_id = manifest
                .acquire_resource(&resource_source, segment, WordOffset::new(6).unwrap())
                .unwrap();
            (binary_id, resource_id)
        };
        drop(binary_source);
        drop(resource_source);
        let structural = proof.structural_fragment_segment(
            segment,
            WordCount::new(7).unwrap(),
            vec![
                proof.fragment_header(ObjectKind::Binary, 4).unwrap(),
                proof.fragment_bigint_limb(BINARY_WINDOW_LEASED),
                proof.fragment_bigint_limb(520),
                proof.fragment_bigint_limb(0),
                proof.fragment_bigint_limb(u64::from(binary_id.get().get())),
                proof.fragment_header(ObjectKind::Resource, 1).unwrap(),
                proof.fragment_lease_id(resource_id.get()).unwrap(),
            ],
            vec![
                proof.fragment_object_start(
                    WordOffset::new(0).unwrap(),
                    FragmentObjectShape::Binary,
                ),
                proof.fragment_object_start(
                    WordOffset::new(5).unwrap(),
                    FragmentObjectShape::Resource,
                ),
            ],
        );
        let roots = [0, 5]
            .map(|offset| {
                proof.fragment_root_location(
                    FragmentRootShape::Boxed,
                    segment,
                    WordOffset::new(offset).unwrap(),
                )
            })
            .into();
        let candidate = proof.fragment_storage_seal_candidate(vec![structural], roots);
        let (storage, _) = candidate.seal().unwrap().into_parts();
        self.fragment_domain
            .begin_local(storage, manifest.seal())
            .unwrap()
            .seal()
            .unwrap()
    }

    fn sealed_leased_binary(
        &self,
        storage: BinaryStorage,
        kind: ObjectKind,
        bit_len: u64,
        bit_start: u64,
        root_aliases: usize,
    ) -> SealedUniqueFragment {
        let owner = BinaryOwnerLease::try_from_storage(storage).ok().unwrap();
        self.sealed_binary_owner(owner, kind, bit_len, bit_start, root_aliases)
    }

    fn sealed_binary_owner(
        &self,
        owner: BinaryOwnerLease,
        kind: ObjectKind,
        bit_len: u64,
        bit_start: u64,
        root_aliases: usize,
    ) -> SealedUniqueFragment {
        assert!(root_aliases > 0);
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let shape = match kind {
            ObjectKind::Binary => FragmentObjectShape::Binary,
            ObjectKind::BitBinary => FragmentObjectShape::BitBinary,
            _ => panic!("a leased binary fixture needs a binary family"),
        };
        let manifest = self
            .fragment_domain
            .region_set_detach_manifest(
                vec![RegionSetDetachBinaryManifestEntry::new(
                    owner,
                    segment,
                    WordOffset::new(4).unwrap(),
                )]
                .into_boxed_slice(),
            )
            .unwrap();
        let words = vec![
            proof.fragment_header(kind, 4).unwrap(),
            proof.fragment_bigint_limb(BINARY_WINDOW_LEASED),
            proof.fragment_bigint_limb(bit_len),
            proof.fragment_bigint_limb(bit_start),
            proof.fragment_bigint_limb(1),
        ];
        let structural = proof.structural_fragment_segment(
            segment,
            WordCount::new(5).unwrap(),
            words,
            vec![proof.fragment_object_start(WordOffset::new(0).unwrap(), shape)],
        );
        let root = proof.fragment_root_location(
            FragmentRootShape::Boxed,
            segment,
            WordOffset::new(0).unwrap(),
        );
        let candidate =
            proof.fragment_storage_seal_candidate(vec![structural], vec![root; root_aliases]);
        let (storage, _) = candidate.seal().unwrap().into_parts();
        self.fragment_domain
            .begin_local(storage, manifest)
            .unwrap()
            .seal()
            .unwrap()
    }

    fn sealed_two_leased_binaries(&self, storage: BinaryStorage) -> SealedUniqueFragment {
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let source = self
            .fragment_domain
            .begin_binary_source(storage)
            .unwrap_or_else(|_| panic!("fixture owner must capture"));
        let mut manifest = self.fragment_domain.begin_manifest().unwrap();
        let first_id = manifest
            .acquire(&source, segment, WordOffset::new(4).unwrap())
            .unwrap();
        let second_id = manifest
            .acquire(&source, segment, WordOffset::new(9).unwrap())
            .unwrap();
        drop(source);
        let mut words = Vec::new();
        for id in [first_id, second_id] {
            words.extend([
                proof.fragment_header(ObjectKind::Binary, 4).unwrap(),
                proof.fragment_bigint_limb(BINARY_WINDOW_LEASED),
                proof.fragment_bigint_limb(520),
                proof.fragment_bigint_limb(0),
                proof.fragment_bigint_limb(u64::from(id.get().get())),
            ]);
        }
        let structural = proof.structural_fragment_segment(
            segment,
            WordCount::new(10).unwrap(),
            words,
            vec![
                proof.fragment_object_start(
                    WordOffset::new(0).unwrap(),
                    FragmentObjectShape::Binary,
                ),
                proof.fragment_object_start(
                    WordOffset::new(5).unwrap(),
                    FragmentObjectShape::Binary,
                ),
            ],
        );
        let roots = [0, 5]
            .map(|offset| {
                proof.fragment_root_location(
                    FragmentRootShape::Boxed,
                    segment,
                    WordOffset::new(offset).unwrap(),
                )
            })
            .into();
        let candidate = proof.fragment_storage_seal_candidate(vec![structural], roots);
        let (storage, _) = candidate.seal().unwrap().into_parts();
        self.fragment_domain
            .begin_local(storage, manifest.seal())
            .unwrap()
            .seal()
            .unwrap()
    }

    fn sealed_many_leased_binaries(
        &self,
        storage: BinaryStorage,
        count: usize,
    ) -> SealedUniqueFragment {
        assert!(count > 0);
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let source = self
            .fragment_domain
            .begin_binary_source(storage)
            .unwrap_or_else(|_| panic!("fixture owner must capture"));
        let mut manifest = self.fragment_domain.begin_manifest().unwrap();
        let tuple_words = 1 + count;
        let mut words = Vec::new();
        words.push(
            proof
                .fragment_header(ObjectKind::Tuple, count as u64)
                .unwrap(),
        );
        for index in 0..count {
            let object_offset = tuple_words + index * 5;
            words.push(proof.fragment_local(
                crate::execution_word::FragmentReferenceKind::Boxed,
                segment,
                WordOffset::new(object_offset as u64).unwrap(),
            ));
        }
        let mut starts = Vec::new();
        starts.push(
            proof.fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Tuple),
        );
        for index in 0..count {
            let object_offset = tuple_words + index * 5;
            let id = manifest
                .acquire(
                    &source,
                    segment,
                    WordOffset::new((object_offset + 4) as u64).unwrap(),
                )
                .unwrap();
            starts.push(proof.fragment_object_start(
                WordOffset::new(object_offset as u64).unwrap(),
                FragmentObjectShape::Binary,
            ));
            words.extend([
                proof.fragment_header(ObjectKind::Binary, 4).unwrap(),
                proof.fragment_bigint_limb(BINARY_WINDOW_LEASED),
                proof.fragment_bigint_limb(520),
                proof.fragment_bigint_limb(0),
                proof.fragment_bigint_limb(u64::from(id.get().get())),
            ]);
        }
        drop(source);
        let structural = proof.structural_fragment_segment(
            segment,
            WordCount::new(words.len() as u64).unwrap(),
            words,
            starts,
        );
        let root = proof.fragment_root_location(
            FragmentRootShape::Boxed,
            segment,
            WordOffset::new(0).unwrap(),
        );
        let candidate = proof.fragment_storage_seal_candidate(vec![structural], vec![root]);
        let (storage, _) = candidate.seal().unwrap().into_parts();
        self.fragment_domain
            .begin_local(storage, manifest.seal())
            .unwrap()
            .seal()
            .unwrap()
    }

    fn sealed_alias_numeric_graph(&self) -> SealedUniqueFragment {
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let words = vec![
            proof.fragment_header(ObjectKind::Tuple, 3).unwrap(),
            proof.fragment_local(
                crate::execution_word::FragmentReferenceKind::Cons,
                segment,
                WordOffset::new(4).unwrap(),
            ),
            proof.fragment_local(
                crate::execution_word::FragmentReferenceKind::Cons,
                segment,
                WordOffset::new(4).unwrap(),
            ),
            proof.fragment_local(
                crate::execution_word::FragmentReferenceKind::Boxed,
                segment,
                WordOffset::new(6).unwrap(),
            ),
            proof.fragment_small(7).unwrap(),
            proof.fragment_nil(),
            proof.fragment_header(ObjectKind::Float, 1).unwrap(),
            proof.fragment_float_payload(-0.0).unwrap(),
            proof.fragment_header(ObjectKind::BigInt, 3).unwrap(),
            proof.fragment_bigint_sign(crate::execution_word::FragmentBigIntSign::Negative),
            proof.fragment_bigint_limb(9),
            proof.fragment_bigint_limb(1),
        ];
        let extent = WordCount::new(words.len() as u64).unwrap();
        let starts = vec![
            proof.fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Tuple),
            proof.fragment_object_start(WordOffset::new(4).unwrap(), FragmentObjectShape::Cons),
            proof.fragment_object_start(WordOffset::new(6).unwrap(), FragmentObjectShape::Float),
            proof.fragment_object_start(WordOffset::new(8).unwrap(), FragmentObjectShape::BigInt),
        ];
        let structural = proof.structural_fragment_segment(segment, extent, words, starts);
        let roots = [
            (FragmentRootShape::Boxed, 0),
            (FragmentRootShape::Boxed, 0),
            (FragmentRootShape::Cons, 4),
            (FragmentRootShape::Boxed, 6),
            (FragmentRootShape::Boxed, 8),
        ]
        .into_iter()
        .map(|(shape, offset)| {
            proof.fragment_root_location(shape, segment, WordOffset::new(offset).unwrap())
        })
        .collect();
        let candidate = proof.fragment_storage_seal_candidate(vec![structural], roots);
        let (storage, _) = candidate.seal().unwrap().into_parts();
        self.fragment_domain
            .begin_local(
                storage,
                self.fragment_domain.empty_local_manifest().unwrap(),
            )
            .unwrap()
            .seal()
            .unwrap()
    }

    fn sealed_two_root_alias_graph(&self) -> (SealedUniqueFragment, Weak<()>) {
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let words = vec![
            proof.fragment_header(ObjectKind::Tuple, 1).unwrap(),
            proof.fragment_local(
                crate::execution_word::FragmentReferenceKind::Cons,
                segment,
                WordOffset::new(2).unwrap(),
            ),
            proof.fragment_small(29).unwrap(),
            proof.fragment_nil(),
        ];
        let structural = proof.structural_fragment_segment(
            segment,
            WordCount::new(4).unwrap(),
            words,
            vec![
                proof
                    .fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Tuple),
                proof.fragment_object_start(WordOffset::new(2).unwrap(), FragmentObjectShape::Cons),
            ],
        );
        let roots = [
            proof.fragment_root_location(
                FragmentRootShape::Boxed,
                segment,
                WordOffset::new(0).unwrap(),
            ),
            proof.fragment_root_location(
                FragmentRootShape::Cons,
                segment,
                WordOffset::new(2).unwrap(),
            ),
        ];
        let mut candidate = proof.fragment_storage_seal_candidate(vec![structural], roots.into());
        let drop_probe = Arc::new(());
        let weak = Arc::downgrade(&drop_probe);
        candidate.install_drop_probe(drop_probe);
        let (storage, _) = candidate.seal().unwrap().into_parts();
        let manifest = self.fragment_domain.empty_local_manifest().unwrap();
        let fragment = self
            .fragment_domain
            .begin_local(storage, manifest)
            .unwrap()
            .seal()
            .unwrap();
        (fragment, weak)
    }

    fn sealed_pid_ref_graph(&self) -> SealedUniqueFragment {
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let boxed = |offset| {
            proof.fragment_local(
                FragmentReferenceKind::Boxed,
                segment,
                WordOffset::new(offset).unwrap(),
            )
        };
        let words = vec![
            proof.fragment_header(ObjectKind::Tuple, 3).unwrap(),
            boxed(4),
            boxed(7),
            boxed(4),
            proof.fragment_header(ObjectKind::Pid, 2).unwrap(),
            proof.fragment_bigint_limb(17),
            proof.fragment_bigint_limb(19),
            proof.fragment_header(ObjectKind::Ref, 1).unwrap(),
            proof.fragment_bigint_limb(23),
            boxed(7),
            proof.fragment_nil(),
        ];
        let starts = [
            (0, FragmentObjectShape::Tuple),
            (4, FragmentObjectShape::Pid),
            (7, FragmentObjectShape::Ref),
            (9, FragmentObjectShape::Cons),
        ]
        .map(|(offset, shape)| proof.fragment_object_start(WordOffset::new(offset).unwrap(), shape))
        .into();
        let roots = [
            (0, FragmentRootShape::Boxed),
            (0, FragmentRootShape::Boxed),
            (4, FragmentRootShape::Boxed),
            (7, FragmentRootShape::Boxed),
            (9, FragmentRootShape::Cons),
        ]
        .map(|(offset, shape)| {
            proof.fragment_root_location(shape, segment, WordOffset::new(offset).unwrap())
        })
        .into();
        let structural = proof.structural_fragment_segment(
            segment,
            WordCount::new(words.len() as u64).unwrap(),
            words,
            starts,
        );
        let (storage, _) = proof
            .fragment_storage_seal_candidate(vec![structural], roots)
            .seal()
            .unwrap()
            .into_parts();
        self.fragment_domain
            .begin_local(
                storage,
                self.fragment_domain.empty_local_manifest().unwrap(),
            )
            .unwrap()
            .seal()
            .unwrap()
    }

    fn sealed_local_identity_graph(&self) -> SealedUniqueFragment {
        let proof = execution_word_proof();
        let first = SegmentId::new(1).unwrap();
        let second = SegmentId::new(2).unwrap();
        let first_words = vec![
            proof.fragment_header(ObjectKind::Tuple, 5).unwrap(),
            proof.fragment_local(
                crate::execution_word::FragmentReferenceKind::Boxed,
                first,
                WordOffset::new(6).unwrap(),
            ),
            proof.fragment_local(
                crate::execution_word::FragmentReferenceKind::Boxed,
                first,
                WordOffset::new(6).unwrap(),
            ),
            proof.fragment_local(
                crate::execution_word::FragmentReferenceKind::Boxed,
                second,
                WordOffset::new(0).unwrap(),
            ),
            proof.fragment_local(
                crate::execution_word::FragmentReferenceKind::Boxed,
                second,
                WordOffset::new(2).unwrap(),
            ),
            proof.fragment_local(
                crate::execution_word::FragmentReferenceKind::Cons,
                first,
                WordOffset::new(12).unwrap(),
            ),
            proof.fragment_header(ObjectKind::Ref, 5).unwrap(),
            proof.fragment_bigint_limb((1 << 18) - 1),
            proof.fragment_bigint_limb((1 << 16) | (1 << 17)),
            proof.fragment_bigint_limb(u64::from(u32::MAX)),
            proof.fragment_bigint_limb(0x43),
            proof.fragment_bigint_limb(0),
            proof.fragment_local(
                crate::execution_word::FragmentReferenceKind::Boxed,
                first,
                WordOffset::new(6).unwrap(),
            ),
            proof.fragment_nil(),
        ];
        let first_structural = proof.structural_fragment_segment(
            first,
            WordCount::new(first_words.len() as u64).unwrap(),
            first_words,
            vec![
                proof
                    .fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Tuple),
                proof.fragment_object_start(WordOffset::new(6).unwrap(), FragmentObjectShape::Ref),
                proof
                    .fragment_object_start(WordOffset::new(12).unwrap(), FragmentObjectShape::Cons),
            ],
        );
        let second_words = vec![
            proof.fragment_header(ObjectKind::Port, 1).unwrap(),
            proof.fragment_bigint_limb((1 << 60) - 1),
            proof.fragment_header(ObjectKind::Pid, 2).unwrap(),
            proof.fragment_bigint_limb((1 << 28) - 1),
            proof.fragment_bigint_limb(u64::from(u32::MAX)),
        ];
        let second_structural = proof.structural_fragment_segment(
            second,
            WordCount::new(second_words.len() as u64).unwrap(),
            second_words,
            vec![
                proof.fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Port),
                proof.fragment_object_start(WordOffset::new(2).unwrap(), FragmentObjectShape::Pid),
            ],
        );
        let roots = [
            (FragmentRootShape::Boxed, first, 0),
            (FragmentRootShape::Boxed, first, 0),
            (FragmentRootShape::Boxed, first, 6),
            (FragmentRootShape::Boxed, second, 0),
            (FragmentRootShape::Boxed, second, 2),
            (FragmentRootShape::Cons, first, 12),
        ]
        .into_iter()
        .map(|(shape, segment, offset)| {
            proof.fragment_root_location(shape, segment, WordOffset::new(offset).unwrap())
        })
        .collect();
        let candidate =
            proof.fragment_storage_seal_candidate(vec![first_structural, second_structural], roots);
        let (storage, _) = candidate.seal().unwrap().into_parts();
        self.fragment_domain
            .begin_local(
                storage,
                self.fragment_domain.empty_local_manifest().unwrap(),
            )
            .unwrap()
            .seal()
            .unwrap()
    }

    fn sealed_external_identity_graph(
        &self,
    ) -> (
        SealedUniqueFragment,
        Weak<()>,
        ExternalNodeLease,
        NodeName,
        u32,
    ) {
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let node = NodeName::parse("fragment-b5-external@identity.test").unwrap();
        let creation = 53;
        let lease = ExternalNodeLease::acquire(node.clone(), creation);
        let reference = Ref::external_with_lease(
            erly_symbols::Ref::new(Atom::known(node.as_str()), creation, &[59, 61, 67]).unwrap(),
            lease.clone(),
        );
        let port = Port::external_with_lease(
            erly_symbols::Port::new(Atom::known(node.as_str()), 71, creation),
            lease.clone(),
        );
        let pid = Pid::external_with_lease(
            erly_symbols::Pid::new(Atom::known(node.as_str()), 73, 79, creation),
            lease.clone(),
        );
        let ref_source = self
            .fragment_domain
            .begin_external_ref_source(reference)
            .unwrap();
        let port_source = self
            .fragment_domain
            .begin_external_port_source(port)
            .unwrap();
        let pid_source = self.fragment_domain.begin_external_pid_source(pid).unwrap();
        let mut manifest = self.fragment_domain.begin_manifest().unwrap();
        let ref_id = manifest
            .acquire_external_identity(&ref_source, segment, WordOffset::new(7).unwrap())
            .unwrap();
        let port_id = manifest
            .acquire_external_identity(&port_source, segment, WordOffset::new(10).unwrap())
            .unwrap();
        let pid_id = manifest
            .acquire_external_identity(&pid_source, segment, WordOffset::new(13).unwrap())
            .unwrap();
        drop((ref_source, port_source, pid_source));
        let marker = crate::execution_word::structural_fragment::FRAGMENT_EXTERNAL_IDENTITY_MARKER;
        let words = vec![
            proof.fragment_header(ObjectKind::Tuple, 4).unwrap(),
            proof.fragment_local(
                FragmentReferenceKind::Boxed,
                segment,
                WordOffset::new(5).unwrap(),
            ),
            proof.fragment_local(
                FragmentReferenceKind::Boxed,
                segment,
                WordOffset::new(5).unwrap(),
            ),
            proof.fragment_local(
                FragmentReferenceKind::Boxed,
                segment,
                WordOffset::new(8).unwrap(),
            ),
            proof.fragment_local(
                FragmentReferenceKind::Boxed,
                segment,
                WordOffset::new(11).unwrap(),
            ),
            proof.fragment_header(ObjectKind::Ref, 2).unwrap(),
            proof.fragment_bigint_limb(marker),
            proof.fragment_bigint_limb(u64::from(ref_id.get().get())),
            proof.fragment_header(ObjectKind::Port, 2).unwrap(),
            proof.fragment_bigint_limb(marker),
            proof.fragment_bigint_limb(u64::from(port_id.get().get())),
            proof.fragment_header(ObjectKind::Pid, 2).unwrap(),
            proof.fragment_bigint_limb(marker),
            proof.fragment_bigint_limb(u64::from(pid_id.get().get())),
        ];
        let structural = proof.structural_fragment_segment(
            segment,
            WordCount::new(words.len() as u64).unwrap(),
            words,
            vec![
                proof
                    .fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Tuple),
                proof.fragment_object_start(WordOffset::new(5).unwrap(), FragmentObjectShape::Ref),
                proof.fragment_object_start(WordOffset::new(8).unwrap(), FragmentObjectShape::Port),
                proof.fragment_object_start(WordOffset::new(11).unwrap(), FragmentObjectShape::Pid),
            ],
        );
        let roots = [
            (FragmentRootShape::Boxed, 0),
            (FragmentRootShape::Boxed, 0),
            (FragmentRootShape::Boxed, 5),
            (FragmentRootShape::Boxed, 8),
            (FragmentRootShape::Boxed, 11),
        ]
        .into_iter()
        .map(|(shape, offset)| {
            proof.fragment_root_location(shape, segment, WordOffset::new(offset).unwrap())
        })
        .collect();
        let mut candidate = proof.fragment_storage_seal_candidate(vec![structural], roots);
        let probe = Arc::new(());
        let weak = Arc::downgrade(&probe);
        candidate.install_drop_probe(probe);
        let (storage, _) = candidate.seal().unwrap().into_parts();
        let fragment = self
            .fragment_domain
            .begin_local(storage, manifest.seal())
            .unwrap()
            .seal()
            .unwrap();
        (fragment, weak, lease, node, creation)
    }

    fn sealed_reference_shape_graph(&self) -> SealedUniqueFragment {
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let words = vec![
            proof.fragment_header(ObjectKind::Tuple, 7).unwrap(),
            proof.fragment_local(
                crate::execution_word::FragmentReferenceKind::Boxed,
                segment,
                WordOffset::new(8).unwrap(),
            ),
            proof.fragment_local(
                crate::execution_word::FragmentReferenceKind::Boxed,
                segment,
                WordOffset::new(10).unwrap(),
            ),
            proof.fragment_local(
                crate::execution_word::FragmentReferenceKind::Boxed,
                segment,
                WordOffset::new(16).unwrap(),
            ),
            proof.fragment_local(
                crate::execution_word::FragmentReferenceKind::Boxed,
                segment,
                WordOffset::new(22).unwrap(),
            ),
            proof.fragment_local(
                crate::execution_word::FragmentReferenceKind::Boxed,
                segment,
                WordOffset::new(28).unwrap(),
            ),
            proof.fragment_local(
                crate::execution_word::FragmentReferenceKind::Boxed,
                segment,
                WordOffset::new(32).unwrap(),
            ),
            proof.fragment_local(
                crate::execution_word::FragmentReferenceKind::Boxed,
                segment,
                WordOffset::new(36).unwrap(),
            ),
            proof.fragment_header(ObjectKind::Ref, 1).unwrap(),
            proof.fragment_bigint_limb(11),
            proof.fragment_header(ObjectKind::Ref, 5).unwrap(),
            proof.fragment_bigint_limb(11),
            proof.fragment_bigint_limb(0),
            proof.fragment_bigint_limb(0),
            proof.fragment_bigint_limb(0),
            proof.fragment_bigint_limb(0),
            proof.fragment_header(ObjectKind::Ref, 5).unwrap(),
            proof.fragment_bigint_limb(1),
            proof.fragment_bigint_limb(1 << 16),
            proof.fragment_bigint_limb(3),
            proof.fragment_bigint_limb(0x43),
            proof.fragment_bigint_limb(0),
            proof.fragment_header(ObjectKind::Ref, 5).unwrap(),
            proof.fragment_bigint_limb(1),
            proof.fragment_bigint_limb((1 << 16) | (1 << 17)),
            proof.fragment_bigint_limb(3),
            proof.fragment_bigint_limb(0x43),
            proof.fragment_bigint_limb(0),
            proof.fragment_header(ObjectKind::Ref, 3).unwrap(),
            proof.fragment_bigint_limb(7),
            proof.fragment_bigint_limb(1 << 16),
            proof.fragment_bigint_limb(3),
            proof.fragment_header(ObjectKind::Ref, 3).unwrap(),
            proof.fragment_bigint_limb(7),
            proof.fragment_bigint_limb(1 << 17),
            proof.fragment_bigint_limb(3),
            proof.fragment_header(ObjectKind::Ref, 3).unwrap(),
            proof.fragment_bigint_limb(7),
            proof.fragment_bigint_limb((1 << 16) | (1 << 17)),
            proof.fragment_bigint_limb(3),
        ];
        let structural = proof.structural_fragment_segment(
            segment,
            WordCount::new(words.len() as u64).unwrap(),
            words,
            [
                (0, FragmentObjectShape::Tuple),
                (8, FragmentObjectShape::Ref),
                (10, FragmentObjectShape::Ref),
                (16, FragmentObjectShape::Ref),
                (22, FragmentObjectShape::Ref),
                (28, FragmentObjectShape::Ref),
                (32, FragmentObjectShape::Ref),
                (36, FragmentObjectShape::Ref),
            ]
            .map(|(offset, shape)| {
                proof.fragment_object_start(WordOffset::new(offset).unwrap(), shape)
            })
            .into(),
        );
        let roots = [0, 8, 10, 16, 22, 28, 32, 36]
            .map(|offset| {
                proof.fragment_root_location(
                    FragmentRootShape::Boxed,
                    segment,
                    WordOffset::new(offset).unwrap(),
                )
            })
            .into();
        let candidate = proof.fragment_storage_seal_candidate(vec![structural], roots);
        let (storage, _) = candidate.seal().unwrap().into_parts();
        self.fragment_domain
            .begin_local(
                storage,
                self.fragment_domain.empty_local_manifest().unwrap(),
            )
            .unwrap()
            .seal()
            .unwrap()
    }

    fn sealed_identity_roots(&self) -> SealedUniqueFragment {
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let words = vec![
            proof.fragment_header(ObjectKind::Ref, 1).unwrap(),
            proof.fragment_bigint_limb(17),
            proof.fragment_header(ObjectKind::Port, 1).unwrap(),
            proof.fragment_bigint_limb(29),
            proof.fragment_header(ObjectKind::Pid, 2).unwrap(),
            proof.fragment_bigint_limb(31),
            proof.fragment_bigint_limb(37),
        ];
        let starts = [
            (0, FragmentObjectShape::Ref),
            (2, FragmentObjectShape::Port),
            (4, FragmentObjectShape::Pid),
        ]
        .map(|(offset, shape)| proof.fragment_object_start(WordOffset::new(offset).unwrap(), shape))
        .into();
        let roots = [0, 2, 4]
            .map(|offset| {
                proof.fragment_root_location(
                    FragmentRootShape::Boxed,
                    segment,
                    WordOffset::new(offset).unwrap(),
                )
            })
            .into();
        let structural = proof.structural_fragment_segment(
            segment,
            WordCount::new(words.len() as u64).unwrap(),
            words,
            starts,
        );
        let candidate = proof.fragment_storage_seal_candidate(vec![structural], roots);
        let (storage, _) = candidate.seal().unwrap().into_parts();
        self.fragment_domain
            .begin_local(
                storage,
                self.fragment_domain.empty_local_manifest().unwrap(),
            )
            .unwrap()
            .seal()
            .unwrap()
    }

    fn sealed_native_record_graph(&self) -> SealedUniqueFragment {
        self.sealed_native_record_graph_with_probe().0
    }

    fn sealed_native_record_graph_with_probe(&self) -> (SealedUniqueFragment, Weak<()>) {
        let proof = execution_word_proof();
        let first = SegmentId::new(1).unwrap();
        let second = SegmentId::new(2).unwrap();
        let module = crate::atom_registry::intern("fragment_record_module").index();
        let name = crate::atom_registry::intern("fragment_record_name").index();
        let field_low = crate::atom_registry::intern("fragment_record_field_low").index();
        let field_high = crate::atom_registry::intern("fragment_record_field_high").index();
        let value_atom = crate::atom_registry::intern("fragment_record_value_atom").index();
        assert!(field_low < field_high);
        let mut first_words = Vec::new();
        let mut first_starts = Vec::new();
        let child = proof.fragment_local(
            crate::execution_word::FragmentReferenceKind::Boxed,
            second,
            WordOffset::new(0).unwrap(),
        );
        proof.append_native_record_fixture(
            first,
            &mut first_words,
            &mut first_starts,
            module,
            name,
            true,
            &[
                (field_high, child),
                (field_low, proof.fragment_small(42).unwrap()),
                (field_high, child),
            ],
        );
        let empty = proof.append_native_record_fixture(
            first,
            &mut first_words,
            &mut first_starts,
            module,
            name,
            false,
            &[],
        );
        let first_structural = proof.structural_fragment_segment(
            first,
            WordCount::new(first_words.len() as u64).unwrap(),
            first_words,
            first_starts,
        );
        let second_words = vec![
            proof.fragment_header(ObjectKind::Tuple, 2).unwrap(),
            proof.fragment_atom(value_atom).unwrap(),
            proof.fragment_nil(),
        ];
        let second_structural = proof.structural_fragment_segment(
            second,
            WordCount::new(second_words.len() as u64).unwrap(),
            second_words,
            vec![
                proof
                    .fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Tuple),
            ],
        );
        let roots = [(first, 0), (first, 0), (first, empty as u64), (second, 0)]
            .into_iter()
            .map(|(segment, offset)| {
                proof.fragment_root_location(
                    FragmentRootShape::Boxed,
                    segment,
                    WordOffset::new(offset).unwrap(),
                )
            })
            .collect();
        let mut candidate =
            proof.fragment_storage_seal_candidate(vec![first_structural, second_structural], roots);
        let drop_probe = Arc::new(());
        let weak = Arc::downgrade(&drop_probe);
        candidate.install_drop_probe(drop_probe);
        let (storage, _) = candidate.seal().unwrap().into_parts();
        let sealed = self
            .fragment_domain
            .begin_local(
                storage,
                self.fragment_domain.empty_local_manifest().unwrap(),
            )
            .unwrap()
            .seal()
            .unwrap();
        (sealed, weak)
    }

    fn sealed_native_record_chain(&self, depth: usize) -> SealedUniqueFragment {
        assert!(depth > 0);
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let module = crate::atom_registry::intern("fragment_chain_module").index();
        let name = crate::atom_registry::intern("fragment_chain_name").index();
        let field = crate::atom_registry::intern("fragment_chain_field").index();
        let mut words = Vec::with_capacity(depth * 12);
        let mut starts = Vec::with_capacity(depth * 3);
        for index in 0..depth {
            let child = if index + 1 == depth {
                proof.fragment_nil()
            } else {
                proof.fragment_local(
                    crate::execution_word::FragmentReferenceKind::Boxed,
                    segment,
                    WordOffset::new(((index + 1) * 12) as u64).unwrap(),
                )
            };
            proof.append_native_record_fixture(
                segment,
                &mut words,
                &mut starts,
                module,
                name,
                false,
                &[(field, child)],
            );
        }
        let structural = proof.structural_fragment_segment(
            segment,
            WordCount::new(words.len() as u64).unwrap(),
            words,
            starts,
        );
        let root = proof.fragment_root_location(
            FragmentRootShape::Boxed,
            segment,
            WordOffset::new(0).unwrap(),
        );
        let candidate = proof.fragment_storage_seal_candidate(vec![structural], vec![root]);
        let (storage, _) = candidate.seal().unwrap().into_parts();
        self.fragment_domain
            .begin_local(
                storage,
                self.fragment_domain.empty_local_manifest().unwrap(),
            )
            .unwrap()
            .seal()
            .unwrap()
    }

    fn sealed_two_segment_alias_graph(&self) -> SealedUniqueFragment {
        let proof = execution_word_proof();
        let first = SegmentId::new(1).unwrap();
        let second = SegmentId::new(2).unwrap();
        let first_words = vec![
            proof.fragment_header(ObjectKind::Tuple, 3).unwrap(),
            proof.fragment_local(
                crate::execution_word::FragmentReferenceKind::Cons,
                first,
                WordOffset::new(4).unwrap(),
            ),
            proof.fragment_local(
                crate::execution_word::FragmentReferenceKind::Cons,
                first,
                WordOffset::new(4).unwrap(),
            ),
            proof.fragment_local(
                crate::execution_word::FragmentReferenceKind::Boxed,
                second,
                WordOffset::new(0).unwrap(),
            ),
            proof.fragment_small(19).unwrap(),
            proof.fragment_nil(),
        ];
        let first_structural = proof.structural_fragment_segment(
            first,
            WordCount::new(first_words.len() as u64).unwrap(),
            first_words,
            vec![
                proof
                    .fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Tuple),
                proof.fragment_object_start(WordOffset::new(4).unwrap(), FragmentObjectShape::Cons),
            ],
        );
        let second_words = vec![
            proof.fragment_header(ObjectKind::BigInt, 3).unwrap(),
            proof.fragment_bigint_sign(crate::execution_word::FragmentBigIntSign::Positive),
            proof.fragment_bigint_limb(17),
            proof.fragment_bigint_limb(3),
        ];
        let second_structural =
            proof.structural_fragment_segment(
                second,
                WordCount::new(second_words.len() as u64).unwrap(),
                second_words,
                vec![proof.fragment_object_start(
                    WordOffset::new(0).unwrap(),
                    FragmentObjectShape::BigInt,
                )],
            );
        let roots = [
            (FragmentRootShape::Boxed, first, 0),
            (FragmentRootShape::Boxed, first, 0),
            (FragmentRootShape::Cons, first, 4),
        ]
        .into_iter()
        .map(|(shape, segment, offset)| {
            proof.fragment_root_location(shape, segment, WordOffset::new(offset).unwrap())
        })
        .collect();
        let candidate =
            proof.fragment_storage_seal_candidate(vec![first_structural, second_structural], roots);
        let (storage, _) = candidate.seal().unwrap().into_parts();
        self.fragment_domain
            .begin_local(
                storage,
                self.fragment_domain.empty_local_manifest().unwrap(),
            )
            .unwrap()
            .seal()
            .unwrap()
    }

    fn sealed_deep_cons_chain(&self, depth: usize) -> SealedUniqueFragment {
        assert!(depth > 0);
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let mut words = Vec::with_capacity(depth * 2);
        let mut starts = Vec::with_capacity(depth);
        for index in 0..depth {
            starts.push(proof.fragment_object_start(
                WordOffset::new((index * 2) as u64).unwrap(),
                FragmentObjectShape::Cons,
            ));
            words.push(proof.fragment_small(index as i64).unwrap());
            if index + 1 == depth {
                words.push(proof.fragment_nil());
            } else {
                words.push(proof.fragment_local(
                    crate::execution_word::FragmentReferenceKind::Cons,
                    segment,
                    WordOffset::new(((index + 1) * 2) as u64).unwrap(),
                ));
            }
        }
        let structural = proof.structural_fragment_segment(
            segment,
            WordCount::new(words.len() as u64).unwrap(),
            words,
            starts,
        );
        let root = proof.fragment_root_location(
            FragmentRootShape::Cons,
            segment,
            WordOffset::new(0).unwrap(),
        );
        let candidate = proof.fragment_storage_seal_candidate(vec![structural], vec![root]);
        let (storage, _) = candidate.seal().unwrap().into_parts();
        self.fragment_domain
            .begin_local(
                storage,
                self.fragment_domain.empty_local_manifest().unwrap(),
            )
            .unwrap()
            .seal()
            .unwrap()
    }

    fn sealed_roots_beyond_compact_segment_envelope(&self) -> SealedUniqueFragment {
        let proof = execution_word_proof();
        let mut segments = Vec::with_capacity(513);
        let mut roots = Vec::with_capacity(514);
        for raw_segment in 1..=513 {
            let segment = SegmentId::new(raw_segment).unwrap();
            let words = vec![proof.fragment_header(ObjectKind::Tuple, 0).unwrap()];
            segments.push(proof.structural_fragment_segment(
                segment,
                WordCount::new(1).unwrap(),
                words,
                vec![proof.fragment_object_start(
                    WordOffset::new(0).unwrap(),
                    FragmentObjectShape::Tuple,
                )],
            ));
            roots.push(proof.fragment_root_location(
                FragmentRootShape::Boxed,
                segment,
                WordOffset::new(0).unwrap(),
            ));
        }
        roots.insert(1, roots[0]);
        let candidate = proof.fragment_storage_seal_candidate(segments, roots);
        let (storage, _) = candidate.seal().unwrap().into_parts();
        self.fragment_domain
            .begin_local(
                storage,
                self.fragment_domain.empty_local_manifest().unwrap(),
            )
            .unwrap()
            .seal()
            .unwrap()
    }
}

fn write_fragment_hamt_node(
    proof: &crate::execution_word::ExecutionWordProof,
    segment: SegmentId,
    pairs: &[(i64, i64)],
    node: &crate::execution_word::hamt_layout::HamtRouteNode,
    words: &mut [FragmentStorageWord],
) -> FragmentStorageWord {
    use crate::execution_word::hamt_layout::HamtRouteNode;

    match node {
        HamtRouteNode::Leaf { pair, offset } => {
            let (key, value) = pairs[*pair];
            words[*offset] = proof.fragment_small(key).unwrap();
            words[*offset + 1] = proof.fragment_small(value).unwrap();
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
            words[*offset + 1] = FragmentStorageWord::from_region_set_scalar(u64::from(*bitmap));
            for (ordinal, child) in children.iter().enumerate() {
                words[*offset + 2 + ordinal] =
                    write_fragment_hamt_node(proof, segment, pairs, child, words);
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
                let (key, value) = pairs[leaf.pair];
                words[leaf.offset] = proof.fragment_small(key).unwrap();
                words[leaf.offset + 1] = proof.fragment_small(value).unwrap();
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

// Check physical storage independently from the requested-byte receipt.
// Amortized capacity and vacant typed-record storage are real allocation.
fn assert_fragment_reserved_geometry(owner: &RegionSetOwner, young_capacity: usize) -> usize {
    let source = LiveB5Source::open(owner).unwrap();
    let descriptor = source.descriptor;
    assert_eq!(descriptor.young_capacity, young_capacity);
    let core = source.core;
    assert_eq!(core.young.words.len(), descriptor.young_capacity);
    assert_eq!(core.old.words.len(), descriptor.old_capacity);
    assert_eq!(
        core.young.starts.len(),
        descriptor.young_capacity.div_ceil(STARTS_PER_BYTE)
    );
    assert_eq!(
        core.old.starts.len(),
        descriptor.old_capacity.div_ceil(STARTS_PER_BYTE)
    );
    assert_eq!(core.cold.len(), descriptor.cold_len);
    assert!(core.cold.capacity() >= descriptor.cold_capacity);
    let expected_bytes = b5_families::physical_requested_bytes(owner);
    assert_eq!(owner.requested_bytes().unwrap(), expected_bytes);
    expected_bytes
}

fn inverse_detach_round_trip(
    domain: &Domain,
    fragment: SealedUniqueFragment,
) -> (RegionSetOwner, Box<[ExecutionWord]>) {
    let source = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let transit = source
        .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
        .unwrap();
    let mut installed = source
        .install_fragment_copy(&domain.lease, Box::new([]), transit)
        .unwrap_or_else(|failure| {
            panic!(
                "the source family fixture must install: {:?}",
                failure.rejection
            )
        });
    let source_before = owner_projection_state(&installed.owner);
    let source_identity = installed.owner.root_scan_identity(&domain.lease).unwrap();
    let detached = installed
        .owner
        .detach_fragment_root_batch_for_test(&domain.lease, &installed.exported_roots)
        .result
        .unwrap();
    assert_eq!(owner_projection_state(&installed.owner), source_before);
    for root in installed.exported_roots.iter().copied() {
        installed
            .owner
            .shallow_validate_root_word(&source_identity, root)
            .unwrap();
    }
    let root_count = installed.exported_roots.len();
    installed.owner.close();

    let mut receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let received = receiver
        .install_fragment_root_batch(
            &domain.lease,
            Box::new([]),
            detached.fragment,
            root_count,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    (receiver, received.exported_roots)
}

fn root_descriptor_reference(owner: &RegionSetOwner, root: ExecutionWord) -> DescriptorReference {
    let DecodedExecutionWord::External(reference) = root.decode().unwrap() else {
        panic!("the fixture root must remain a resident descriptor");
    };
    owner
        .descriptor_reference(NonZeroU32::new(reference.owner_slot()).unwrap())
        .unwrap()
}

fn resident_map_pairs(
    owner: &RegionSetOwner,
    root: ExecutionWord,
) -> Vec<(ExecutionWord, ExecutionWord)> {
    owner
        .with_owner_term_ref(root, |term| {
            let mut pairs = Vec::new();
            let visited = term
                .visit_map_entries(|key, value| {
                    pairs.push((key.execution_word(), value.execution_word()));
                    true
                })
                .unwrap()
                .expect("the selected root is a resident map");
            assert_eq!(visited, pairs.len());
            pairs
        })
        .unwrap()
}

#[derive(Default)]
struct OwnedVisitSummary {
    tuples: usize,
    conses: usize,
    smalls: usize,
    nils: usize,
    floats: usize,
    bigints: usize,
    references: usize,
    ends: usize,
}

impl OwnedTermVisitor for OwnedVisitSummary {
    type Error = ();

    fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), Self::Error> {
        match event {
            OwnedTermVisitEvent::BeginTuple { .. } => self.tuples += 1,
            OwnedTermVisitEvent::BeginCons => self.conses += 1,
            OwnedTermVisitEvent::Small(_) => self.smalls += 1,
            OwnedTermVisitEvent::Nil => self.nils += 1,
            OwnedTermVisitEvent::Float(_) => self.floats += 1,
            OwnedTermVisitEvent::BigInt { .. } => self.bigints += 1,
            OwnedTermVisitEvent::Reference(_) => self.references += 1,
            OwnedTermVisitEvent::End => self.ends += 1,
            OwnedTermVisitEvent::Atom(_)
            | OwnedTermVisitEvent::Port(_)
            | OwnedTermVisitEvent::Pid(_)
            | OwnedTermVisitEvent::Binary { .. }
            | OwnedTermVisitEvent::BeginMap { .. }
            | OwnedTermVisitEvent::BeginFun(_)
            | OwnedTermVisitEvent::BeginNativeRecord(_) => {}
        }
        Ok(())
    }
}

fn module_literal_enclosing_tuple_plan(role_count: usize) -> PreparedTermBuildPlan {
    PreparedTermBuildPlan::build(role_count, |builder, roots| {
        let mut fields = Vec::with_capacity(role_count + 1);
        for ordinal in 0..role_count {
            fields.push(builder.existing(roots.get(ordinal).unwrap())?);
        }
        fields.push(builder.small(83)?);
        let result = builder.tuple(&fields)?;
        builder.select_result(result)
    })
    .unwrap()
}

fn module_literal_identity_enclosing_tuple_plan(
    pid: Pid,
    reference: Ref,
    port: Port,
    resource: ResourceRef,
) -> PreparedTermBuildPlan {
    PreparedTermBuildPlan::build(1, |builder, roots| {
        let literal = builder.existing(roots.get(0).unwrap())?;
        let pid = builder.pid(pid)?;
        let reference = builder.reference(reference)?;
        let port = builder.port(port)?;
        let resource = builder.resource(resource)?;
        let result = builder.tuple(&[literal, pid, reference, port, resource])?;
        builder.select_result(result)
    })
    .unwrap()
}

fn owned_term_exit_envelope_plan(role_count: usize, identity: Pid) -> PreparedTermBuildPlan {
    PreparedTermBuildPlan::build(role_count, |builder, roots| {
        let tag = builder.atom(Atom::known("EXIT"))?;
        let sender = builder.pid(identity)?;
        let mut fields = Vec::with_capacity(role_count + 2);
        fields.push(tag);
        fields.push(sender);
        for ordinal in 0..role_count {
            fields.push(builder.existing(roots.get(ordinal).unwrap())?);
        }
        let result = builder.tuple(&fields)?;
        builder.select_result(result)
    })
    .unwrap()
}

fn owned_term_trace_apply_plan(role_count: usize, identity: Pid) -> PreparedTermBuildPlan {
    PreparedTermBuildPlan::build(role_count, |builder, roots| {
        let pid = builder.pid(identity)?;
        let mega = builder.unsigned_integer((1_u64 << 60) - 1)?;
        let seconds = builder.unsigned_integer(1_u64 << 60)?;
        let microseconds = builder.unsigned_integer(u64::MAX)?;
        let timestamp = builder.tuple(&[mega, seconds, microseconds])?;
        let apply = builder.atom(Atom::known("apply"))?;
        let module = builder.atom(Atom::known("erlang"))?;
        let function = builder.atom(Atom::known("send"))?;
        let arity = builder.signed_integer(i64::MAX)?;
        let apply_token = builder.tuple(&[apply, module, function, arity])?;
        let mut fields = Vec::with_capacity(role_count + 3);
        fields.push(pid);
        fields.push(timestamp);
        fields.push(apply_token);
        for ordinal in 0..role_count {
            fields.push(builder.existing(roots.get(ordinal).unwrap())?);
        }
        let result = builder.tuple(&fields)?;
        builder.select_result(result)
    })
    .unwrap()
}

fn owned_term_identity_down_plan(
    role_count: usize,
    monitor_ref: Ref,
    object: Pid,
    port: Port,
    resource: ResourceRef,
) -> PreparedTermBuildPlan {
    PreparedTermBuildPlan::build(role_count, |builder, roots| {
        let down = builder.atom(Atom::known("DOWN"))?;
        let process = builder.atom(Atom::known("process"))?;
        let normal = builder.atom(Atom::known("normal"))?;
        let monitor_ref = builder.reference(monitor_ref)?;
        let object = builder.pid(object)?;
        let port = builder.port(port)?;
        let resource = builder.resource(resource)?;
        let down = builder.tuple(&[down, monitor_ref, process, object, normal])?;
        let mut fields = Vec::with_capacity(role_count + 4);
        fields.extend([down, monitor_ref, port, resource]);
        for ordinal in 0..role_count {
            fields.push(builder.existing(roots.get(ordinal).unwrap())?);
        }
        let result = builder.tuple(&fields)?;
        builder.select_result(result)
    })
    .unwrap()
}

fn assert_resident_pid(owner: &RegionSetOwner, root: ExecutionWord, expected: &Pid) {
    if let DecodedExecutionWord::LocalPid { id, serial } = root.decode().unwrap() {
        assert_eq!(
            expected.internal_parts_in_vm(&owner.live_header().unwrap().vm),
            Some((id, serial))
        );
        owner
            .with_owner_term_ref(root, |term| {
                assert_eq!(
                    term.with_pid(Clone::clone).unwrap().as_ref(),
                    Some(expected)
                );
            })
            .unwrap();
        return;
    }
    assert!(
        !expected.is_internal(),
        "internal PIDs must use immediate storage"
    );
    let DecodedExecutionWord::External(reference) = root.decode().unwrap() else {
        panic!("a built pid must be one resident descriptor");
    };
    let descriptor = owner
        .descriptor_reference(NonZeroU32::new(reference.owner_slot()).unwrap())
        .unwrap();
    let ResidentDescriptorView::Pid(pid) = owner.project_descriptor(descriptor).unwrap() else {
        panic!("a built pid must use the resident PID descriptor authority");
    };
    assert_eq!(&pid.identity, expected);
}

fn assert_resident_ref(owner: &RegionSetOwner, root: ExecutionWord, expected: &Ref) {
    if expected.is_internal() {
        assert!(matches!(
            root.decode().unwrap(),
            DecodedExecutionWord::Direct(_)
        ));
        owner
            .with_owner_term_ref(root, |term| {
                term.with_ordinary_ref(|reference| {
                    assert_eq!(reference, expected);
                    assert_eq!(reference.ids(), expected.ids());
                })
                .unwrap()
                .unwrap();
            })
            .unwrap();
        return;
    }
    let DecodedExecutionWord::External(reference) = root.decode().unwrap() else {
        panic!("a built reference must be one resident descriptor");
    };
    let descriptor = owner
        .descriptor_reference(NonZeroU32::new(reference.owner_slot()).unwrap())
        .unwrap();
    let ResidentDescriptorView::Ref(reference) = owner.project_descriptor(descriptor).unwrap()
    else {
        panic!("a built reference must use the resident Ref descriptor authority");
    };
    assert_eq!(&reference.identity, expected);
}

fn assert_resident_port(owner: &RegionSetOwner, root: ExecutionWord, expected: &Port) {
    let DecodedExecutionWord::External(reference) = root.decode().unwrap() else {
        panic!("a built port must be one resident descriptor");
    };
    let descriptor = owner
        .descriptor_reference(NonZeroU32::new(reference.owner_slot()).unwrap())
        .unwrap();
    let ResidentDescriptorView::Port(port) = owner.project_descriptor(descriptor).unwrap() else {
        panic!("a built port must use the resident Port descriptor authority");
    };
    assert_eq!(&port.identity, expected);
}

fn assert_resident_resource(owner: &RegionSetOwner, root: ExecutionWord, expected: &ResourceRef) {
    let DecodedExecutionWord::External(reference) = root.decode().unwrap() else {
        panic!("a built resource must be one resident descriptor");
    };
    let descriptor = owner
        .descriptor_reference(NonZeroU32::new(reference.owner_slot()).unwrap())
        .unwrap();
    let ResidentDescriptorView::Resource(resource) = owner.project_descriptor(descriptor).unwrap()
    else {
        panic!("a built resource must use the resident Resource descriptor authority");
    };
    assert!(resource.resource.ptr_eq(expected));
}

fn assert_exact_integer(term: RegionSetTermRef<'_>, expected: impl Into<NumBigInt>) {
    let observed = match term.as_number().unwrap().unwrap() {
        RegionSetNumber::Small(value) => NumBigInt::from(value),
        RegionSetNumber::BigInt(value) => value,
        RegionSetNumber::Float(_) => panic!("an integer builder must not publish a float"),
    };
    assert_eq!(observed, expected.into());
}

#[test]
#[allow(
    clippy::result_large_err,
    reason = "source-preserving refusals return the exact unboxed prepared cohort"
)]
fn fused_tuple_update_relocates_existing_compound_roots_once() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let seed = PreparedTermBuildPlan::build(0, |builder, _| {
        let nested = builder.small(17)?;
        let child = builder.tuple(&[nested])?;
        let other = builder.small(23)?;
        let tuple = builder.tuple(&[child, other])?;
        builder.select_result(tuple)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let seed = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            seed,
        )
        .unwrap();
    let plan = PreparedTermBuildPlan::build(2, |builder, roots| {
        let source = builder.existing(roots.get(0).unwrap())?;
        let replacement = builder.existing(roots.get(1).unwrap())?;
        let tuple = builder.tuple_update(source, 2, &[(1, replacement)])?;
        builder.select_result(tuple)
    })
    .unwrap()
    .prepare_same_vm_native_record_term_build(
        crate::PreparedModuleLiteralValueBatch::empty(),
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(2, Box::new([0, 1])).unwrap(),
    )
    .unwrap();
    let commit = owner
        .install_prepared_same_vm_module_literal_term_build(
            &domain.lease,
            Box::new([seed.exported_root, ExecutionWord::small(29).unwrap()]),
            plan,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    owner
        .with_owner_term_ref(commit.exported_root, |tuple| {
            assert_eq!(tuple.tuple_arity().unwrap(), Some(2));
            tuple
                .with_tuple_element(0, |child| {
                    child
                        .with_tuple_element(0, |value| assert_eq!(value.as_small(), Some(17)))
                        .unwrap()
                        .unwrap();
                })
                .unwrap()
                .unwrap();
            tuple
                .with_tuple_element(1, |value| assert_eq!(value.as_small(), Some(29)))
                .unwrap()
                .unwrap();
        })
        .unwrap();
    owner
        .with_owner_term_ref(commit.rewritten_existing_roots[0], |tuple| {
            tuple
                .with_tuple_element(1, |value| assert_eq!(value.as_small(), Some(23)))
                .unwrap()
                .unwrap();
        })
        .unwrap();
    owner.close();
    // The fused native-record builder copies selected module literals into
    // its direct result graph without publishing an area binding.
    for empty_map in [false, true] {
        let literal = if empty_map {
            EtfTerm::Map(Vec::new())
        } else {
            EtfTerm::Tuple(vec![EtfTerm::List {
                elements: vec![EtfTerm::SmallInteger(7), EtfTerm::SmallInteger(9)],
                tail: Box::new(EtfTerm::Nil),
            }])
        };
        let cohort = domain
            .lease
            .activate_module_literal_image(
                &[ModuleLiteralInput::etf(&literal)],
                module_literal_activation_identity(),
                |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
            )
            .unwrap();
        for inject_refusal in [false, true] {
            let input = FreshB5Input {
                young: FreshDirectInput {
                    words: vec![
                        ObjectStorageWord::header(ObjectKind::Tuple, 3).unwrap(),
                        ObjectStorageWord::execution(ExecutionWord::small(17).unwrap()),
                        ObjectStorageWord::execution(ExecutionWord::small(23).unwrap()),
                        ObjectStorageWord::execution(ExecutionWord::small(29).unwrap()),
                    ]
                    .into_boxed_slice(),
                    starts: vec![
                        DirectStartShape::Boxed,
                        DirectStartShape::Interior,
                        DirectStartShape::Interior,
                        DirectStartShape::Interior,
                    ]
                    .into_boxed_slice(),
                    capacity: 32,
                },
                old: FreshDirectInput::empty(),
                resident_descriptors: Box::new([]),
                descriptor_capacity: 0,
            };
            let mut owner = RegionSetOwner::build(&domain.lease, input).unwrap();
            let mut source = owner
                .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
                .unwrap();
            if empty_map {
                // The ordinary growth producer reserves real typed-record
                // bytes together with the newly requested cold slot.
                let grown = owner
                    .grow_stopped(
                        Box::new([source, source]),
                        B5Growth {
                            young_capacity: 32,
                            old_capacity: 0,
                            cold_capacity: 1,
                        },
                    )
                    .unwrap_or_else(|failure| {
                        panic!("typed reserve fixture refused: {:?}", failure.rejection)
                    });
                owner = grown.owner;
                assert_eq!(grown.roots[0], grown.roots[1]);
                source = grown.roots[0];
            }
            let roots = [source, source];
            let before = owner_projection_state(&owner);
            let lifecycle = domain.lease.fragment_lifecycle_snapshot_for_test();
            if !inject_refusal {
                let foreign = Domain::new();
                let foreign_cohort = foreign
                    .lease
                    .activate_module_literal_image(
                        &[ModuleLiteralInput::etf(&literal)],
                        module_literal_activation_identity(),
                        |atom| {
                            Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom))
                        },
                    )
                    .unwrap();
                let foreign_before = foreign.lease.fragment_lifecycle_snapshot_for_test();
                let foreign_prepared = PreparedTermBuildPlan::build(3, |builder, roles| {
                    let source = builder.existing(roles.get(0).unwrap())?;
                    let left = builder.existing(roles.get(1).unwrap())?;
                    let right = builder.existing(roles.get(2).unwrap())?;
                    let result = builder.tuple_update(source, 3, &[(1, left), (2, right)])?;
                    builder.select_result(result)
                })
                .unwrap()
                .prepare_same_vm_native_record_term_build(
                    prepare_module_literal_batch(&foreign_cohort, &[0, 0], &foreign.lease),
                    |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                    TermBuildRootMap::from_complete_inventory_ordinals(2, Box::new([0])).unwrap(),
                )
                .unwrap();
                let (foreign_prepared, rejection) = owner
                    .try_install_prepared_record_build(
                        &domain.lease,
                        &roots,
                        foreign_prepared,
                        RegionSetFragmentInstallVHeapBase::default(),
                        |_| {},
                    )
                    .err()
                    .expect("a foreign literal cannot join valid local record roots");
                assert_eq!(
                    rejection,
                    RegionSetFragmentInstallRejection::SourceVmMismatch
                );
                assert_eq!(owner_projection_state(&owner), before);
                assert_eq!(
                    foreign.lease.fragment_lifecycle_snapshot_for_test(),
                    foreign_before
                );
                assert_eq!(foreign_prepared.imported.roles.len(), 2);
                assert_eq!(foreign_prepared.imported.shared.len(), 1);
                assert!(!foreign_prepared.retire_contained());
            }
            let prepared = PreparedTermBuildPlan::build(3, |builder, roles| {
                let source = builder.existing(roles.get(0).unwrap())?;
                let left = builder.existing(roles.get(1).unwrap())?;
                let right = builder.existing(roles.get(2).unwrap())?;
                let result = builder.tuple_update(source, 3, &[(1, left), (2, right)])?;
                builder.select_result(result)
            })
            .unwrap()
            .prepare_same_vm_native_record_term_build(
                prepare_module_literal_batch(&cohort, &[0, 0], &domain.lease),
                |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                TermBuildRootMap::from_complete_inventory_ordinals(2, Box::new([0])).unwrap(),
            )
            .unwrap();
            let prepared = if inject_refusal {
                let prepared = match owner.try_install_shared_literal_record_build(
                    &domain.lease,
                    &roots,
                    prepared,
                    RegionSetFragmentInstallVHeapBase::default(),
                    |_| {},
                    OwnedTermImportBatchFaultSelector::selected(
                        OwnedTermImportBatchFaultPoint::Copy(
                            FragmentHeapCopyFaultPoint::BeforeSwap,
                        ),
                    ),
                ) {
                    Ok(Err(prepared)) => prepared,
                    Ok(Ok(_)) => panic!("the record writer cannot publish area-capable inputs"),
                    Err((_, rejection)) => {
                        panic!("the record attempt must retain this prepared area: {rejection:?}")
                    }
                };
                assert_eq!(owner_projection_state(&owner), before);

                let faulted = PreparedTermBuildPlan::build(3, |builder, roles| {
                    let source = builder.existing(roles.get(0).unwrap())?;
                    let left = builder.existing(roles.get(1).unwrap())?;
                    let right = builder.existing(roles.get(2).unwrap())?;
                    let result = builder.tuple_update(source, 3, &[(1, left), (2, right)])?;
                    builder.select_result(result)
                })
                .unwrap()
                .prepare_same_vm_native_record_term_build(
                    prepare_module_literal_batch(&cohort, &[0, 0], &domain.lease),
                    |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                    TermBuildRootMap::from_complete_inventory_ordinals(2, Box::new([0])).unwrap(),
                )
                .unwrap();
                assert!(
                    owner
                        .install_prepared_same_vm_module_literal_term_build_with_fault(
                            &domain.lease,
                            Box::new(roots),
                            faulted,
                            RegionSetFragmentInstallVHeapBase::default(),
                            OwnedTermImportBatchFaultPoint::Copy(
                                FragmentHeapCopyFaultPoint::BeforeSwap,
                            ),
                        )
                        .is_err()
                );
                assert_eq!(owner_projection_state(&owner), before);
                let after_lifecycle = domain.lease.fragment_lifecycle_snapshot_for_test();
                let mut expected_lifecycle = lifecycle;
                expected_lifecycle.admission_attempts += 1;
                expected_lifecycle.admitted_candidates += 1;
                assert_eq!(after_lifecycle, expected_lifecycle);
                prepared
            } else {
                match owner.try_install_prepared_record_build(
                    &domain.lease,
                    &roots,
                    prepared,
                    RegionSetFragmentInstallVHeapBase::default(),
                    |_| {},
                ) {
                    Ok(Err(prepared)) => prepared,
                    Ok(Ok(_)) => panic!("the record writer cannot publish area-capable inputs"),
                    Err((_, rejection)) => panic!("record fallback refused: {rejection:?}"),
                }
            };
            let commit = owner
                .install_prepared_same_vm_module_literal_term_build(
                    &domain.lease,
                    Box::new(roots),
                    prepared,
                    RegionSetFragmentInstallVHeapBase::default(),
                )
                .unwrap();
            assert!(commit.literal_area_admissions.is_empty());
            assert_eq!(commit.constructed_objects, 1);
            assert_eq!(commit.constructed_words, 4);
            let source = commit.rewritten_existing_roots[0];
            owner
                .with_term_ref(&domain.lease, commit.exported_root, |tuple| {
                    assert_eq!(
                        tuple.tuple_element_word(1).unwrap(),
                        tuple.tuple_element_word(2).unwrap()
                    );
                    tuple
                        .with_tuple_element(0, |value| assert_eq!(value.as_small(), Some(17)))
                        .unwrap()
                        .unwrap();
                    tuple
                        .with_tuple_element(1, |literal| {
                            let DecodedExecutionWord::Direct(_) = literal.word.decode().unwrap()
                            else {
                                panic!("the copied module literal uses destination storage")
                            };
                            if empty_map {
                                assert_eq!(
                                    imported_build::checked_map_root_kind(&owner, literal.word),
                                    DirectMapAllocationKind::FlatMap { pair_count: 0 }
                                );
                                return;
                            }
                            assert_eq!(literal.tuple_arity().unwrap(), Some(1));
                            literal
                                .with_tuple_element(0, |list| {
                                    let mut values = Vec::new();
                                    assert_eq!(
                                        list.visit_list(2, |item| {
                                            let RegionSetListItem::Element(value) = item else {
                                                panic!("literal list must stay proper")
                                            };
                                            values.push(value.as_small().unwrap());
                                            true
                                        })
                                        .unwrap(),
                                        RegionSetListVisit::Proper { elements: 2 }
                                    );
                                    assert_eq!(values, [7, 9]);
                                })
                                .unwrap()
                                .unwrap();
                        })
                        .unwrap()
                        .unwrap();
                })
                .unwrap();
            owner
                .with_term_ref(&domain.lease, source, |source| {
                    source
                        .with_tuple_element(1, |value| assert_eq!(value.as_small(), Some(23)))
                        .unwrap()
                        .unwrap();
                    source
                        .with_tuple_element(2, |value| assert_eq!(value.as_small(), Some(29)))
                        .unwrap()
                        .unwrap();
                })
                .unwrap();
            owner.close();
        }
    }
}

fn atom(name: &str) -> AtomIndex {
    AtomIndex::pack(
        Atom::from_utf8(name.as_bytes()).expect("valid test atom"),
        0,
        0,
    )
}

// A real inline cold leaf for tests of descriptor custody and reuse.
// BigInt and Float semantic tests construct direct boxed leaves instead.
fn cold_integer(seed: u64) -> ResidentDescriptorInput {
    ResidentDescriptorInput::Port(ResidentPortDescriptor {
        identity: Port::external(erly_symbols::Port::new(
            Atom::known("cold-port@identity.test"),
            seed,
            0,
        )),
    })
}

fn direct_bigint_words(sign: ResidentBigIntSign, limbs: &[u64]) -> Vec<ObjectStorageWord> {
    validate_canonical_bigint_slice(sign, limbs).expect("canonical test bigint");
    let proof = execution_word_proof();
    let mut words = Vec::with_capacity(limbs.len() + 2);
    words.push(
        ObjectStorageWord::header(ObjectKind::BigInt, u64::try_from(limbs.len() + 1).unwrap())
            .unwrap(),
    );
    words.push(ObjectStorageWord::from_raw(
        proof.fragment_bigint_sign(sign).raw(),
    ));
    for &limb in limbs {
        words.push(ObjectStorageWord::from_raw(
            proof.fragment_bigint_limb(limb).raw(),
        ));
    }
    words
}

fn direct_bigint_owner(
    domain: &Domain,
    values: &[(ResidentBigIntSign, &[u64])],
) -> (RegionSetOwner, Vec<ExecutionWord>) {
    let mut young = FreshDirectInput::empty();
    let indices = values
        .iter()
        .map(|(sign, limbs)| append_direct_object(&mut young, direct_bigint_words(*sign, limbs)))
        .collect::<Vec<_>>();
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
    let roots = indices
        .into_iter()
        .map(|index| {
            owner
                .direct_execution_word_for_test(DirectSpace::Young, index, DirectKind::Boxed)
                .unwrap()
        })
        .collect();
    (owner, roots)
}

fn direct_float_words(value: f64) -> [ObjectStorageWord; 2] {
    assert!(value.is_finite());
    [
        ObjectStorageWord::header(ObjectKind::Float, 1).unwrap(),
        ObjectStorageWord::from_raw(value.to_bits()),
    ]
}

fn direct_float_owner(domain: &Domain, values: &[f64]) -> (RegionSetOwner, Vec<ExecutionWord>) {
    let mut young = FreshDirectInput::empty();
    let indices = values
        .iter()
        .map(|value| append_direct_object(&mut young, direct_float_words(*value)))
        .collect::<Vec<_>>();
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
    let roots = indices
        .into_iter()
        .map(|index| {
            owner
                .direct_execution_word_for_test(DirectSpace::Young, index, DirectKind::Boxed)
                .unwrap()
        })
        .collect();
    (owner, roots)
}

fn direct_local_ref_words(domain: &Domain, ids: &[u32]) -> Vec<ObjectStorageWord> {
    let identity = domain.vm.mint_ref_words(ids).unwrap();
    let payload = LocalRefPayload::for_owner(&identity, &domain.vm)
        .unwrap()
        .unwrap();
    payload.object_words().unwrap()[..payload.physical_words()].to_vec()
}

fn reference(_domain: &Domain, ids: [u32; 3]) -> ResidentDescriptorInput {
    ResidentDescriptorInput::Ref(ResidentRefDescriptor {
        identity: Ref::external(
            erly_symbols::Ref::new(Atom::known("cold-ref@identity.test"), 0, &ids).unwrap(),
        ),
    })
}

fn magic_reference(domain: &Domain, ids: [u32; 3]) -> ResidentDescriptorInput {
    magic_reference_input(
        domain.vm.mint_ref(ids).unwrap(),
        MagicPayload::new(Arc::new(0x84_u64)),
    )
}

fn magic_reference_input(identity: Ref, payload: MagicPayload) -> ResidentDescriptorInput {
    ResidentDescriptorInput::MagicRef(ContainedMagicRefDescriptor::settled(identity, payload))
}

fn magic_only_input(
    identity: Ref,
    payload: MagicPayload,
    descriptor_capacity: usize,
) -> FreshB5Input {
    FreshB5Input {
        young: FreshDirectInput::empty(),
        old: FreshDirectInput::empty(),
        resident_descriptors: vec![Some(magic_reference_input(identity, payload))]
            .into_boxed_slice(),
        descriptor_capacity,
    }
}

fn tracked_magic_payload(
    panic_payload_drops: Option<Arc<AtomicUsize>>,
) -> (MagicPayload, Arc<AtomicUsize>, Arc<AtomicUsize>) {
    let saves = Arc::new(AtomicUsize::new(0));
    let drops = Arc::new(AtomicUsize::new(0));
    let payload = MagicPayload::with_save_hook(
        Arc::new(TestMagicProgram {
            saves: Arc::clone(&saves),
            drops: Arc::clone(&drops),
            panic_payload_drops,
        }),
        track_magic_save,
    );
    (payload, saves, drops)
}

fn port(domain: &Domain, id: u64) -> ResidentDescriptorInput {
    ResidentDescriptorInput::Port(ResidentPortDescriptor {
        identity: domain.vm.mint_port(id).unwrap(),
    })
}

fn resource(resource: ResourceRef) -> ResidentDescriptorInput {
    ResidentDescriptorInput::Resource(ContainedResourceDescriptor::new(resource))
}

fn resource_fixture(
    panic_payload_drops: Option<Arc<AtomicUsize>>,
) -> (ResourceRef, Arc<AtomicUsize>, Arc<AtomicUsize>) {
    let close_calls = Arc::new(AtomicUsize::new(0));
    let drops = Arc::new(AtomicUsize::new(0));
    let payload: Arc<dyn crate::ErasedResource> = Arc::new(TestResourcePayload {
        closed: AtomicBool::new(false),
        close_calls: Arc::clone(&close_calls),
        drops: Arc::clone(&drops),
        panic_payload_drops,
    });
    (
        ResourceRef::from_erased(payload, "dreamvm_term::tests::B5Resource"),
        close_calls,
        drops,
    )
}

fn ordinary_resource() -> ResidentDescriptorInput {
    let (resource_ref, _, _) = resource_fixture(None);
    resource(resource_ref)
}

fn resource_only_input(resource_ref: ResourceRef, descriptor_capacity: usize) -> FreshB5Input {
    FreshB5Input {
        young: FreshDirectInput::empty(),
        old: FreshDirectInput::empty(),
        resident_descriptors: vec![Some(resource(resource_ref))].into_boxed_slice(),
        descriptor_capacity,
    }
}

fn external_pid(_domain: &Domain, id: u32, serial: u32) -> ResidentDescriptorInput {
    ResidentDescriptorInput::Pid(ResidentPidDescriptor {
        identity: Pid::external(erly_symbols::Pid::new(
            Atom::known("cold-pid-fixture@identity.test"),
            id,
            serial,
            31,
        )),
    })
}

fn fun(domain: &Domain, children: Box<[ExecutionWord]>) -> ResidentDescriptorInput {
    ResidentDescriptorInput::Fun(ResidentFunDescriptor {
        module: atom("fun_module"),
        function: atom("fun_function"),
        creator: Some(domain.vm.mint_pid(0, 0).unwrap()),
        children: ResidentChildren::new(children),
        new_uniq: Some(core::array::from_fn(|index| index as u8)),
        arity: 2,
        fun_label: 17,
        index: 3,
        old_index: -8,
        old_uniq: 91,
        carrier: FunCarrier::Local,
    })
}

fn external_fun(arity: u32) -> ResidentDescriptorInput {
    ResidentDescriptorInput::Fun(ResidentFunDescriptor {
        module: atom("external_fun_module"),
        function: atom("external_fun_function"),
        creator: None,
        children: ResidentChildren::new(Box::new([])),
        new_uniq: None,
        arity,
        fun_label: u32::MAX,
        index: 0,
        old_index: 0,
        old_uniq: 0,
        carrier: FunCarrier::GlobalExport,
    })
}

fn nil_word() -> ExecutionWord {
    ExecutionWord::nil()
}

fn direct_input(len: usize, first: DirectStartShape) -> FreshDirectInput {
    direct_input_with_capacity(len, len, first)
}

fn direct_input_with_capacity(
    len: usize,
    capacity: usize,
    first: DirectStartShape,
) -> FreshDirectInput {
    assert!(len <= capacity);
    if len == 0 {
        return FreshDirectInput {
            words: Box::new([]),
            starts: Box::new([]),
            capacity,
        };
    }
    let mut words = vec![ObjectStorageWord::execution(nil_word()); len];
    let mut starts = vec![DirectStartShape::Interior; len];
    match first {
        DirectStartShape::Boxed => {
            words[0] = ObjectStorageWord::header(ObjectKind::Tuple, (len - 1) as u64).unwrap();
            starts[0] = DirectStartShape::Boxed;
        }
        DirectStartShape::Cons => {
            assert!(len.is_multiple_of(2));
            for index in (0..len).step_by(2) {
                starts[index] = DirectStartShape::Cons;
            }
        }
        DirectStartShape::Vacant | DirectStartShape::Interior => {
            panic!("a fresh direct input begins at an object start")
        }
    }
    FreshDirectInput {
        words: words.into_boxed_slice(),
        starts: starts.into_boxed_slice(),
        capacity,
    }
}

fn append_direct_object(
    input: &mut FreshDirectInput,
    words: impl IntoIterator<Item = ObjectStorageWord>,
) -> usize {
    let mut existing_words = input.words.to_vec();
    let mut existing_starts = input.starts.to_vec();
    let start = existing_words.len();
    for (offset, word) in words.into_iter().enumerate() {
        existing_words.push(word);
        existing_starts.push(if offset == 0 {
            DirectStartShape::Boxed
        } else {
            DirectStartShape::Interior
        });
    }
    input.words = existing_words.into_boxed_slice();
    input.starts = existing_starts.into_boxed_slice();
    input.capacity = input.capacity.max(input.words.len());
    start
}

fn inline_binary_words(kind: ObjectKind, bit_len: u64, data: &[u64]) -> Vec<ObjectStorageWord> {
    assert!(matches!(kind, ObjectKind::Binary | ObjectKind::BitBinary));
    assert_eq!(data.len(), bit_len.div_ceil(64) as usize);
    let mut words = Vec::with_capacity(3 + data.len());
    words.push(
        ObjectStorageWord::header(kind, (2 + data.len()) as u64).expect("small binary header"),
    );
    words.push(ObjectStorageWord::from_raw(BINARY_WINDOW_INLINE));
    words.push(ObjectStorageWord::from_raw(bit_len));
    words.extend(data.iter().copied().map(ObjectStorageWord::from_raw));
    words
}

fn leased_binary_words(
    kind: ObjectKind,
    bit_start: u64,
    bit_len: u64,
    one_based_lease_slot: u32,
    slot_generation: DescriptorSlotGeneration,
) -> Vec<ObjectStorageWord> {
    vec![
        ObjectStorageWord::header(kind, 5).expect("leased binary header"),
        ObjectStorageWord::from_raw(BINARY_WINDOW_LEASED),
        ObjectStorageWord::from_raw(bit_len),
        ObjectStorageWord::from_raw(bit_start),
        ObjectStorageWord::execution(external_word(one_based_lease_slot)),
        ObjectStorageWord::from_raw(slot_generation.get()),
    ]
}

fn active_writable_binary_words(
    kind: ObjectKind,
    bit_start: u64,
    bit_len: u64,
    writer_epoch: u64,
    one_based_lease_slot: u32,
    slot_generation: DescriptorSlotGeneration,
) -> Vec<ObjectStorageWord> {
    vec![
        ObjectStorageWord::header(kind, 6).expect("active writable binary header"),
        ObjectStorageWord::from_raw(BINARY_WINDOW_ACTIVE_WRITABLE),
        ObjectStorageWord::from_raw(bit_len),
        ObjectStorageWord::from_raw(bit_start),
        ObjectStorageWord::from_raw(writer_epoch),
        ObjectStorageWord::execution(external_word(one_based_lease_slot)),
        ObjectStorageWord::from_raw(slot_generation.get()),
    ]
}

fn active_writable_fixture(
    domain: &Domain,
    capacity: usize,
    bytes: &[u8],
    bit_len: u64,
) -> (RegionSetOwner, ExecutionWord, ExecutionWord) {
    let mut descriptor = ResidentBinaryLeaseDescriptor::try_active_writable(capacity)
        .expect("the active fixture allocation is bounded");
    descriptor
        .owner
        .append_active_writable(bytes, bit_len, None)
        .expect("the fixture payload fits its active allocation");
    let mut young = FreshDirectInput::empty();
    let active_index = append_direct_object(
        &mut young,
        active_writable_binary_words(
            if bit_len.is_multiple_of(8) {
                ObjectKind::Binary
            } else {
                ObjectKind::BitBinary
            },
            0,
            bit_len,
            descriptor.writable_epoch,
            1,
            DescriptorSlotGeneration::INITIAL,
        ),
    );
    let leased_start = u64::from(bit_len >= 528) * 8;
    let leased_len = bit_len.saturating_sub(leased_start);
    let leased_index = append_direct_object(
        &mut young,
        leased_binary_words(
            if leased_len.is_multiple_of(8) {
                ObjectKind::Binary
            } else {
                ObjectKind::BitBinary
            },
            leased_start,
            leased_len,
            1,
            DescriptorSlotGeneration::INITIAL,
        ),
    );
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young,
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![Some(ResidentDescriptorInput::BinaryLease(descriptor))]
                .into_boxed_slice(),
            descriptor_capacity: 1,
        },
    )
    .expect("the active fixture has one coherent descriptor and two read windows");
    let active = owner
        .direct_execution_word_for_test(DirectSpace::Young, active_index, DirectKind::Boxed)
        .unwrap();
    let leased = owner
        .direct_execution_word_for_test(DirectSpace::Young, leased_index, DirectKind::Boxed)
        .unwrap();
    (owner, active, leased)
}

fn binary_lease(generation: BinaryLeaseGeneration, bytes: Arc<[u8]>) -> ResidentDescriptorInput {
    binary_storage_lease(generation, BinaryStorage::ordinary(bytes))
}

fn binary_storage_lease(
    generation: BinaryLeaseGeneration,
    storage: BinaryStorage,
) -> ResidentDescriptorInput {
    ResidentDescriptorInput::BinaryLease(
        ResidentBinaryLeaseDescriptor::try_from_storage(generation, storage)
            .ok()
            .expect("the fixture storage is one admitted lease owner"),
    )
}

fn writable_binary_storage(capacity: usize, bit_len: u64) -> BinaryStorage {
    let bytes = vec![0xa5; bit_len.div_ceil(8) as usize];
    BinaryStorage::writable(capacity)
        .continue_writable(0, &bytes, bit_len, bit_len)
        .expect("a fresh writable allocation has exact spare capacity")
}

fn native_resource_binary_descriptor(
    generation: BinaryLeaseGeneration,
    lease: NativeResourceBinaryLease,
) -> ResidentDescriptorInput {
    binary_storage_lease(generation, BinaryStorage::native_resource(lease))
}

// Build fixtures through the production map writer while retaining every
// source field and caller root across a possible stopped replacement.
fn append_canonical_map_fields(
    owner: &mut RegionSetOwner,
    domain: &Domain,
    roots: &mut [ExecutionWord],
    fields: &[ExecutionWord],
) -> ExecutionWord {
    assert_eq!(fields.len() % 2, 0);
    let mut pairs = fields
        .chunks_exact(2)
        .map(|pair| [pair[0], pair[1]])
        .collect::<Vec<_>>();
    pairs.sort_by(|left, right| {
        owner
            .with_owner_term_ref_pair(left[0], right[0], |left, right| {
                left.total_cmp(&right).unwrap()
            })
            .unwrap()
    });
    assert!(
        pairs.windows(2).all(|pair| owner
            .with_owner_term_ref_pair(pair[0][0], pair[1][0], |left, right| left
                .total_cmp(&right)
                .unwrap())
            .unwrap()
            .is_lt()),
        "fixture map keys must be unique"
    );
    let retained = roots.len();
    let mut inventory = roots.to_vec();
    inventory.extend(pairs.into_iter().flatten());
    let count = inventory.len();
    let plan = PreparedTermBuildPlan::build(count, |builder, input| {
        let mut pairs = Vec::new();
        for index in (retained..count).step_by(2) {
            pairs.push((
                builder.existing(input.get(index).unwrap())?,
                builder.existing(input.get(index + 1).unwrap())?,
            ));
        }
        let map = builder.canonical_map_from_destination_ordered_roots(&pairs)?;
        builder.select_result(map)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(
            count,
            (0..count).collect::<Vec<_>>().into_boxed_slice(),
        )
        .unwrap(),
    )
    .unwrap();
    let commit = owner
        .install_prepared_term_build(
            &domain.lease,
            inventory.into_boxed_slice(),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap();
    if let Some(rewritten) = commit.rewritten_existing_roots {
        roots.copy_from_slice(&rewritten[..retained]);
    }
    commit.exported_root
}

fn canonical_map_owner(
    domain: &Domain,
    fields: &[ExecutionWord],
) -> (RegionSetOwner, ExecutionWord) {
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let map = append_canonical_map_fields(&mut owner, domain, &mut Vec::new(), fields);
    (owner, map)
}

// Retain the historical physically Flat shape through a real literal Area.
// Ordinary canonical map construction promotes these wide inputs to HAMTs.
fn physically_flat_literal_maps(
    domain: &Domain,
    maps: &[Vec<ExecutionWord>],
) -> (
    RegionSetOwner,
    Vec<ExecutionWord>,
    crate::ResidentPersistentTermStoreVersion,
) {
    let fixture = HamtFragmentDomain::new(&domain.vm);
    let proof = execution_word_proof();
    let segment = SegmentId::new(1).unwrap();
    let scalar = |word: ExecutionWord| match word.decode().unwrap() {
        DecodedExecutionWord::Small(value) => proof.fragment_small(value).unwrap(),
        DecodedExecutionWord::Atom(index) => proof.fragment_atom(index).unwrap(),
        DecodedExecutionWord::Nil => proof.fragment_nil(),
        DecodedExecutionWord::EmptyTuple => proof.fragment_empty_tuple(),
        _ => panic!("the physical Flat fixture accepts scalar fields"),
    };
    let mut version =
        crate::ResidentPersistentTermStoreVersion::new(domain.owner.fragment_publication_domain());
    for (index, fields) in maps.iter().enumerate() {
        // A persistent value owns one complete Fragment graph. Sibling roots
        // in one backing cannot be published as independent values.
        let mut words = Vec::new();
        let mut starts = Vec::new();
        let mut roots = Vec::new();
        assert_eq!(fields.len() % 2, 0);
        let pairs = fields.len() / 2;
        let keys_start = words.len();
        if pairs != 0 {
            starts.push(proof.fragment_object_start(
                WordOffset::new(keys_start as u64).unwrap(),
                FragmentObjectShape::Tuple,
            ));
            words.push(
                proof
                    .fragment_header(ObjectKind::Tuple, pairs as u64)
                    .unwrap(),
            );
            words.extend(fields.chunks_exact(2).map(|pair| scalar(pair[0])));
        }
        let start = words.len();
        starts.push(proof.fragment_object_start(
            WordOffset::new(start as u64).unwrap(),
            FragmentObjectShape::FlatMap,
        ));
        words.push(
            proof
                .fragment_header(ObjectKind::FlatMap, (pairs + 2) as u64)
                .unwrap(),
        );
        words.push(FragmentStorageWord::from_region_set_scalar(pairs as u64));
        words.push(if pairs == 0 {
            proof.fragment_empty_tuple()
        } else {
            proof.fragment_local(
                FragmentReferenceKind::Boxed,
                segment,
                WordOffset::new(keys_start as u64).unwrap(),
            )
        });
        words.extend(fields.chunks_exact(2).map(|pair| scalar(pair[1])));
        roots.push(proof.fragment_root_location(
            FragmentRootShape::Boxed,
            segment,
            WordOffset::new(start as u64).unwrap(),
        ));
        let structural = proof.structural_fragment_segment(
            segment,
            WordCount::new(words.len() as u64).unwrap(),
            words,
            starts,
        );
        let (storage, _) = proof
            .fragment_storage_seal_candidate(vec![structural], roots)
            .seal()
            .unwrap()
            .into_parts();
        let fragment = fixture
            .fragment_domain
            .begin_local(
                storage,
                fixture.fragment_domain.empty_local_manifest().unwrap(),
            )
            .unwrap()
            .seal()
            .unwrap();
        let value = fragment
            .into_owned_roots()
            .unwrap()
            .into_terms()
            .next()
            .unwrap();
        version = publish_persistent_term_mutation(
            version
                .put(OwnedTerm::portable_small(index as i64).unwrap(), value)
                .unwrap(),
        );
    }
    let values = (0..maps.len())
        .map(|index| {
            version
                .lookup(OwnedTerm::portable_small(index as i64).unwrap())
                .unwrap()
                .unwrap()
        })
        .collect::<Vec<_>>();
    let prepared = OwnedTerm::prepare_same_vm_process_import_batch(values, |atom| {
        Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom))
    })
    .unwrap();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let commit = owner
        .install_prepared_same_vm_owned_term_import_batch(
            &domain.lease,
            Box::new([]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let roots = commit.exported_roots.into_vec();
    drop(commit.literal_area_admissions);
    (owner, roots, version)
}

// Raw child-carrier fixtures exercise tracing and failure atomicity, not
// native-record semantics. Every requested edge is a real cold child slot.
fn cold_compound(children: usize) -> ResidentDescriptorInput {
    assert!(children > 0);
    native_record(children - 1)
}

fn corrupt_cold_compound(owner: &mut RegionSetOwner, slot: NonZeroU32) {
    let record = owner.core.as_mut().unwrap().cold[slot.get() as usize - 1]
        .record
        .native_record_mut();
    record.children.slots = Box::new([]);
}

// Raw cold-record custody only. Semantic record tests construct real
// definition graphs through the canonical builder or Fragment fixture helper.
fn native_record(field_count: usize) -> ResidentDescriptorInput {
    ResidentDescriptorInput::NativeRecord(
        ResidentNativeRecordDescriptor::new(vec![nil_word(); field_count + 1].into_boxed_slice())
            .unwrap(),
    )
}

fn with_native_record_definition<R>(
    owner: &RegionSetOwner,
    record: &ResidentNativeRecordDescriptor,
    read: impl for<'source> FnOnce(ResidentNativeRecordDefinition<'source>) -> R,
) -> R {
    let source = LiveB5Source::open_region_set_detach(owner).unwrap();
    let definition = ResidentNativeRecordDefinition::new(
        NativeRecordDefinitionSource::Live(&source),
        record.definition(),
        record.field_count(),
    )
    .unwrap();
    definition.validate_fields(record.field_count()).unwrap();
    read(definition)
}

fn persistent_small(value: i64) -> PersistentRoot {
    PersistentRoot::inline(PortableImmediate::small(value).unwrap())
}

fn persistent_store(domain: &Domain) -> Arc<PersistentMapStore> {
    Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domain.vm.clone(),
            vec![(persistent_small(1), persistent_small(10))],
        )
        .unwrap(),
    )
}

fn inhabited_input() -> FreshB5Input {
    FreshB5Input {
        young: direct_input(2, DirectStartShape::Boxed),
        old: direct_input_with_capacity(2, 4, DirectStartShape::Cons),
        resident_descriptors: vec![Some(cold_compound(4)), Some(native_record(2))]
            .into_boxed_slice(),
        descriptor_capacity: 2,
    }
}

fn all_admitted_input(domain: &Domain) -> FreshB5Input {
    let mut young = direct_input_with_capacity(4, 23, DirectStartShape::Boxed);
    append_direct_object(&mut young, inline_binary_words(ObjectKind::Binary, 0, &[]));
    append_direct_object(
        &mut young,
        direct_bigint_words(ResidentBigIntSign::Negative, &[0x1234, 0x5678]),
    );
    append_direct_object(&mut young, direct_float_words(-12.5));
    FreshB5Input {
        young,
        old: direct_input_with_capacity(2, 25, DirectStartShape::Cons),
        resident_descriptors: vec![
            Some(reference(domain, [7, 8, 9])),
            Some(magic_reference(domain, [10, 11, 12])),
            Some(fun(domain, vec![nil_word(), nil_word()].into_boxed_slice())),
            Some(port(domain, 13)),
            Some(ordinary_resource()),
            Some(external_pid(domain, 17, 19)),
            Some(cold_compound(4)),
            Some(binary_lease(
                BinaryLeaseGeneration::Young,
                Arc::from(vec![0x5a; 1024]),
            )),
            Some(ResidentDescriptorInput::MatchContext(
                ResidentMatchContextDescriptor::new(nil_word(), 0, 0).unwrap(),
            )),
            Some(native_record(2)),
        ]
        .into_boxed_slice(),
        descriptor_capacity: 10,
    }
}

const RELOCATION_GROWTH: B5Growth = B5Growth {
    young_capacity: 9,
    old_capacity: 7,
    cold_capacity: 5,
};

const ALL_ADMITTED_GROWTH: B5Growth = B5Growth {
    young_capacity: 27,
    old_capacity: 29,
    cold_capacity: 12,
};

fn external_word(one_based_slot: u32) -> ExecutionWord {
    ExecutionWord::external(ExternalKind::Boxed, one_based_slot, 0).unwrap()
}

fn relocation_fixture(domain: &Domain) -> (RegionSetOwner, Box<[ExecutionWord]>) {
    let input = FreshB5Input {
        young: direct_input_with_capacity(4, 6, DirectStartShape::Boxed),
        old: direct_input_with_capacity(2, 6, DirectStartShape::Cons),
        resident_descriptors: vec![Some(cold_compound(4)), Some(native_record(2))]
            .into_boxed_slice(),
        descriptor_capacity: 3,
    };
    let mut owner = RegionSetOwner::build(&domain.lease, input).unwrap();
    let young = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let old = owner
        .direct_execution_word_for_test(DirectSpace::Old, 0, DirectKind::Cons)
        .unwrap();
    let flat_map = ExecutionWord::external(ExternalKind::Boxed, 1, 0).unwrap();
    let native_record = ExecutionWord::external(ExternalKind::Boxed, 2, 0).unwrap();

    owner
        .overwrite_direct_execution_for_test(DirectSpace::Young, 1, old)
        .unwrap();
    owner
        .overwrite_direct_execution_for_test(DirectSpace::Young, 2, flat_map)
        .unwrap();
    owner
        .overwrite_direct_execution_for_test(DirectSpace::Young, 3, old)
        .unwrap();
    owner
        .overwrite_direct_execution_for_test(DirectSpace::Old, 0, ExecutionWord::small(17).unwrap())
        .unwrap();
    owner
        .overwrite_descriptor_child_for_test(NonZeroU32::new(1).unwrap(), 0, young)
        .unwrap();
    owner
        .overwrite_descriptor_child_for_test(NonZeroU32::new(1).unwrap(), 1, old)
        .unwrap();
    owner
        .overwrite_descriptor_child_for_test(NonZeroU32::new(1).unwrap(), 2, old)
        .unwrap();
    owner
        .overwrite_descriptor_child_for_test(NonZeroU32::new(1).unwrap(), 3, native_record)
        .unwrap();
    owner
        .overwrite_descriptor_child_for_test(NonZeroU32::new(2).unwrap(), 0, old)
        .unwrap();
    owner
        .overwrite_descriptor_child_for_test(NonZeroU32::new(2).unwrap(), 1, flat_map)
        .unwrap();

    let roots = vec![
        young,
        old,
        old,
        flat_map,
        native_record,
        ExecutionWord::small(-91).unwrap(),
    ]
    .into_boxed_slice();
    (owner, roots)
}

struct CollectionFixture {
    owner: RegionSetOwner,
    roots: Box<[ExecutionWord]>,
    unreachable_resource_drops: Arc<AtomicUsize>,
}

fn collection_fixture(domain: &Domain) -> CollectionFixture {
    let (unreachable_resource, _, unreachable_resource_drops) = resource_fixture(None);
    let input = FreshB5Input {
        young: direct_input_with_capacity(6, 8, DirectStartShape::Cons),
        old: FreshDirectInput::empty(),
        resident_descriptors: vec![
            Some(cold_integer(99)),
            Some(cold_compound(4)),
            Some(resource(unreachable_resource)),
            Some(native_record(2)),
        ]
        .into_boxed_slice(),
        descriptor_capacity: 6,
    };
    let mut owner = RegionSetOwner::build(&domain.lease, input).unwrap();
    let first = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Cons)
        .unwrap();
    let last = owner
        .direct_execution_word_for_test(DirectSpace::Young, 4, DirectKind::Cons)
        .unwrap();
    let flat_map = external_word(2);
    let native_record = external_word(4);

    owner
        .overwrite_direct_execution_for_test(DirectSpace::Young, 0, last)
        .unwrap();
    owner
        .overwrite_direct_execution_for_test(DirectSpace::Young, 1, flat_map)
        .unwrap();
    owner
        .overwrite_direct_execution_for_test(
            DirectSpace::Young,
            2,
            ExecutionWord::small(200).unwrap(),
        )
        .unwrap();
    owner
        .overwrite_direct_execution_for_test(
            DirectSpace::Young,
            3,
            ExecutionWord::small(201).unwrap(),
        )
        .unwrap();
    owner
        .overwrite_direct_execution_for_test(DirectSpace::Young, 4, first)
        .unwrap();
    owner
        .overwrite_direct_execution_for_test(DirectSpace::Young, 5, native_record)
        .unwrap();
    owner
        .overwrite_descriptor_child_for_test(NonZeroU32::new(2).unwrap(), 0, first)
        .unwrap();
    owner
        .overwrite_descriptor_child_for_test(NonZeroU32::new(2).unwrap(), 1, last)
        .unwrap();
    owner
        .overwrite_descriptor_child_for_test(NonZeroU32::new(2).unwrap(), 2, native_record)
        .unwrap();
    owner
        .overwrite_descriptor_child_for_test(NonZeroU32::new(2).unwrap(), 3, flat_map)
        .unwrap();
    owner
        .overwrite_descriptor_child_for_test(NonZeroU32::new(4).unwrap(), 0, flat_map)
        .unwrap();
    owner
        .overwrite_descriptor_child_for_test(NonZeroU32::new(4).unwrap(), 1, last)
        .unwrap();

    CollectionFixture {
        owner,
        roots: vec![
            last,
            native_record,
            last,
            ExecutionWord::small(-17).unwrap(),
        ]
        .into_boxed_slice(),
        unreachable_resource_drops,
    }
}

fn all_admitted_relocation_fixture(domain: &Domain) -> (RegionSetOwner, Box<[ExecutionWord]>) {
    let mut input = all_admitted_input(domain);
    let direct_map_keys_start = append_direct_object(
        &mut input.young,
        [
            ObjectStorageWord::header(ObjectKind::Tuple, 2).unwrap(),
            ObjectStorageWord::execution(ExecutionWord::small(3).unwrap()),
            ObjectStorageWord::execution(ExecutionWord::small(7).unwrap()),
        ],
    );
    let direct_map_start = append_direct_object(
        &mut input.young,
        [
            ObjectStorageWord::header(ObjectKind::FlatMap, 4).unwrap(),
            ObjectStorageWord::from_raw(2),
            ObjectStorageWord::execution(nil_word()),
            ObjectStorageWord::execution(ExecutionWord::small(5).unwrap()),
            ObjectStorageWord::execution(ExecutionWord::small(11).unwrap()),
        ],
    );
    let mut owner = RegionSetOwner::build(&domain.lease, input).unwrap();
    let direct_map = owner
        .direct_execution_word_for_test(DirectSpace::Young, direct_map_start, DirectKind::Boxed)
        .unwrap();
    let direct_map_keys = owner
        .direct_execution_word_for_test(
            DirectSpace::Young,
            direct_map_keys_start,
            DirectKind::Boxed,
        )
        .unwrap();
    owner
        .overwrite_direct_execution_for_test(
            DirectSpace::Young,
            direct_map_start + 2,
            direct_map_keys,
        )
        .unwrap();
    let young = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let old = owner
        .direct_execution_word_for_test(DirectSpace::Old, 0, DirectKind::Cons)
        .unwrap();
    let binary = owner
        .direct_execution_word_for_test(DirectSpace::Young, 4, DirectKind::Boxed)
        .unwrap();
    let big_int = owner
        .direct_execution_word_for_test(DirectSpace::Young, 7, DirectKind::Boxed)
        .unwrap();
    let float = owner
        .direct_execution_word_for_test(DirectSpace::Young, 11, DirectKind::Boxed)
        .unwrap();
    let reference = external_word(1);
    let magic_reference = external_word(2);
    let fun = external_word(3);
    let port = external_word(4);
    let resource = external_word(5);
    let pid = external_word(6);
    let legacy_flat_map = external_word(7);
    let match_context = external_word(9);
    let native_record = external_word(10);

    owner
        .overwrite_direct_execution_for_test(DirectSpace::Young, 1, old)
        .unwrap();
    owner
        .overwrite_direct_execution_for_test(DirectSpace::Young, 2, direct_map)
        .unwrap();
    owner
        .overwrite_direct_execution_for_test(DirectSpace::Young, 3, young)
        .unwrap();
    owner
        .overwrite_direct_execution_for_test(DirectSpace::Old, 0, young)
        .unwrap();
    owner
        .overwrite_direct_execution_for_test(DirectSpace::Old, 1, native_record)
        .unwrap();
    owner
        .overwrite_descriptor_child_for_test(NonZeroU32::new(3).unwrap(), 0, young)
        .unwrap();
    owner
        .overwrite_descriptor_child_for_test(NonZeroU32::new(3).unwrap(), 1, old)
        .unwrap();
    owner
        .overwrite_descriptor_child_for_test(NonZeroU32::new(7).unwrap(), 0, old)
        .unwrap();
    owner
        .overwrite_descriptor_child_for_test(NonZeroU32::new(7).unwrap(), 1, big_int)
        .unwrap();
    owner
        .overwrite_descriptor_child_for_test(NonZeroU32::new(7).unwrap(), 2, native_record)
        .unwrap();
    owner
        .overwrite_descriptor_child_for_test(NonZeroU32::new(7).unwrap(), 3, legacy_flat_map)
        .unwrap();
    owner
        .overwrite_descriptor_child_for_test(NonZeroU32::new(9).unwrap(), 0, binary)
        .unwrap();
    owner
        .overwrite_descriptor_child_for_test(NonZeroU32::new(10).unwrap(), 0, young)
        .unwrap();
    owner
        .overwrite_descriptor_child_for_test(NonZeroU32::new(10).unwrap(), 1, legacy_flat_map)
        .unwrap();

    let DecodedExecutionWord::Direct(direct_reference) = direct_map.decode().unwrap() else {
        panic!("the selected FlatMap family is a direct resident allocation");
    };
    let source = LiveB5Source::open(&owner).unwrap();
    let (space, start, _) = source
        .direct_coordinate(direct_reference, RelocationWordLocation::Root(0))
        .unwrap();
    let view = DirectMapAllocationView::at(&source, space, start)
        .unwrap()
        .expect("the selected map has a checked direct allocation");
    assert_eq!(
        view.kind(),
        DirectMapAllocationKind::FlatMap { pair_count: 2 }
    );
    assert!(!view.is_private());
    assert_eq!(
        resident_map_pairs(&owner, direct_map),
        vec![
            (
                ExecutionWord::small(3).unwrap(),
                ExecutionWord::small(5).unwrap(),
            ),
            (
                ExecutionWord::small(7).unwrap(),
                ExecutionWord::small(11).unwrap(),
            ),
        ]
    );

    let roots = vec![
        young,
        young,
        old,
        big_int,
        float,
        reference,
        magic_reference,
        fun,
        port,
        resource,
        pid,
        legacy_flat_map,
        binary,
        match_context,
        native_record,
        big_int,
    ]
    .into_boxed_slice();
    (owner, roots)
}

struct BinaryGraphFixture {
    owner: RegionSetOwner,
    roots: Box<[ExecutionWord]>,
    payload: Arc<[u8]>,
    young_binary_index: usize,
    young_bit_binary_index: usize,
    young_inline_index: usize,
    old_binary_index: usize,
}

fn binary_graph_fixture(domain: &Domain) -> BinaryGraphFixture {
    binary_graph_fixture_with_cold_capacity(domain, 6)
}

fn binary_graph_fixture_with_cold_capacity(
    domain: &Domain,
    cold_capacity: usize,
) -> BinaryGraphFixture {
    let payload: Arc<[u8]> = Arc::from(vec![0x5a; 1024]);
    let mut young = direct_input_with_capacity(5, 5, DirectStartShape::Boxed);
    let young_binary_index = append_direct_object(
        &mut young,
        leased_binary_words(
            ObjectKind::Binary,
            0,
            1024,
            1,
            DescriptorSlotGeneration::INITIAL,
        ),
    );
    let young_bit_binary_index = append_direct_object(
        &mut young,
        leased_binary_words(
            ObjectKind::BitBinary,
            3,
            701,
            1,
            DescriptorSlotGeneration::INITIAL,
        ),
    );
    let young_inline_index = append_direct_object(
        &mut young,
        inline_binary_words(ObjectKind::BitBinary, 9, &[0xff80_0000_0000_0000]),
    );
    young.capacity += 2;

    let mut old = FreshDirectInput::empty();
    let old_binary_index = append_direct_object(
        &mut old,
        leased_binary_words(
            ObjectKind::Binary,
            8,
            2048,
            2,
            DescriptorSlotGeneration::INITIAL,
        ),
    );
    old.capacity += 2;
    old.capacity += young.words.len();

    let input = FreshB5Input {
        young,
        old,
        resident_descriptors: vec![
            Some(binary_lease(
                BinaryLeaseGeneration::Young,
                Arc::clone(&payload),
            )),
            Some(binary_lease(
                BinaryLeaseGeneration::Old,
                Arc::clone(&payload),
            )),
            Some(ResidentDescriptorInput::MatchContext(
                ResidentMatchContextDescriptor::new(nil_word(), 17, 701).unwrap(),
            )),
            Some(cold_compound(4)),
        ]
        .into_boxed_slice(),
        descriptor_capacity: cold_capacity,
    };
    let mut owner = RegionSetOwner::build(&domain.lease, input).unwrap();
    let tuple = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let young_binary = owner
        .direct_execution_word_for_test(DirectSpace::Young, young_binary_index, DirectKind::Boxed)
        .unwrap();
    let young_bit_binary = owner
        .direct_execution_word_for_test(
            DirectSpace::Young,
            young_bit_binary_index,
            DirectKind::Boxed,
        )
        .unwrap();
    let young_inline = owner
        .direct_execution_word_for_test(DirectSpace::Young, young_inline_index, DirectKind::Boxed)
        .unwrap();
    let old_binary = owner
        .direct_execution_word_for_test(DirectSpace::Old, old_binary_index, DirectKind::Boxed)
        .unwrap();
    let match_context = external_word(3);
    let flat_map = external_word(4);

    owner
        .overwrite_direct_execution_for_test(DirectSpace::Young, 1, young_binary)
        .unwrap();
    owner
        .overwrite_direct_execution_for_test(DirectSpace::Young, 2, young_bit_binary)
        .unwrap();
    owner
        .overwrite_direct_execution_for_test(DirectSpace::Young, 3, match_context)
        .unwrap();
    owner
        .overwrite_direct_execution_for_test(DirectSpace::Young, 4, flat_map)
        .unwrap();
    owner
        .overwrite_descriptor_child_for_test(NonZeroU32::new(3).unwrap(), 0, young_bit_binary)
        .unwrap();
    owner
        .overwrite_descriptor_child_for_test(NonZeroU32::new(4).unwrap(), 0, tuple)
        .unwrap();
    owner
        .overwrite_descriptor_child_for_test(NonZeroU32::new(4).unwrap(), 1, young_binary)
        .unwrap();
    owner
        .overwrite_descriptor_child_for_test(NonZeroU32::new(4).unwrap(), 2, old_binary)
        .unwrap();
    owner
        .overwrite_descriptor_child_for_test(NonZeroU32::new(4).unwrap(), 3, flat_map)
        .unwrap();

    BinaryGraphFixture {
        owner,
        roots: vec![tuple, tuple, match_context, old_binary, young_inline].into_boxed_slice(),
        payload,
        young_binary_index,
        young_bit_binary_index,
        young_inline_index,
        old_binary_index,
    }
}

struct NativeBinaryGraphFixture {
    owner: RegionSetOwner,
    roots: Box<[ExecutionWord]>,
    lease: NativeResourceBinaryLease,
    allocation_drops: Arc<AtomicUsize>,
}

fn native_binary_graph_fixture(domain: &Domain) -> NativeBinaryGraphFixture {
    let allocation_drops = Arc::new(AtomicUsize::new(0));
    let lease = native_binary_lease(vec![0x6b; 1_024], Arc::clone(&allocation_drops));
    let mut young = FreshDirectInput::empty();
    let binary_index = append_direct_object(
        &mut young,
        leased_binary_words(
            ObjectKind::Binary,
            0,
            4_096,
            1,
            DescriptorSlotGeneration::INITIAL,
        ),
    );
    let bit_binary_index = append_direct_object(
        &mut young,
        leased_binary_words(
            ObjectKind::BitBinary,
            3,
            701,
            1,
            DescriptorSlotGeneration::INITIAL,
        ),
    );
    young.capacity += 3;
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young,
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(native_resource_binary_descriptor(
                    BinaryLeaseGeneration::Young,
                    lease.clone(),
                )),
                Some(ResidentDescriptorInput::MatchContext(
                    ResidentMatchContextDescriptor::new(nil_word(), 17, 701).unwrap(),
                )),
            ]
            .into_boxed_slice(),
            descriptor_capacity: 3,
        },
    )
    .unwrap();
    let binary = owner
        .direct_execution_word_for_test(DirectSpace::Young, binary_index, DirectKind::Boxed)
        .unwrap();
    let bit_binary = owner
        .direct_execution_word_for_test(DirectSpace::Young, bit_binary_index, DirectKind::Boxed)
        .unwrap();
    let match_context = external_word(2);
    owner
        .overwrite_descriptor_child_for_test(NonZeroU32::new(2).unwrap(), 0, bit_binary)
        .unwrap();

    NativeBinaryGraphFixture {
        owner,
        roots: vec![binary, binary, bit_binary, match_context].into_boxed_slice(),
        lease,
        allocation_drops,
    }
}

#[allow(
    clippy::large_enum_variant,
    reason = "the test snapshot keeps every exact descriptor observation inline"
)]
#[derive(Debug, PartialEq, Eq)]
enum DescriptorProjectionState {
    Vacant {
        slot: usize,
        generation: DescriptorSlotGeneration,
        age: HeapObjectAge,
        placement: HeapObjectPlacement,
    },
    Ref {
        reference: DescriptorReference,
        identity: Ref,
    },
    MagicRef {
        reference: DescriptorReference,
        identity: Ref,
        payload_address: usize,
    },
    Fun {
        reference: DescriptorReference,
        module: AtomIndex,
        function: AtomIndex,
        creator: Option<Pid>,
        environment: Box<[ExecutionWord]>,
        new_uniq: Option<[u8; 16]>,
        arity: u32,
        fun_label: u32,
        index: u32,
        old_index: i32,
        old_uniq: u32,
        carrier: FunCarrier,
    },
    Port {
        reference: DescriptorReference,
        identity: Port,
    },
    Resource {
        reference: DescriptorReference,
        identity: usize,
        closed: bool,
    },
    Pid {
        reference: DescriptorReference,
        identity: Pid,
    },
    LiteralArea {
        reference: DescriptorReference,
        fragment: crate::execution_word::UniqueFragmentIdentity,
        roots: Box<[ResolvedFragmentRoot]>,
        semantic_words: u64,
        physical_words: u64,
    },
    BinaryLease {
        reference: DescriptorReference,
        payload_address: usize,
        root_identity: usize,
        retained_bytes: usize,
        generation: BinaryLeaseGeneration,
    },
    MatchContext {
        reference: DescriptorReference,
        source: ExecutionWord,
        bit_position: u64,
        bit_end: u64,
    },
    NativeRecord {
        reference: DescriptorReference,
        children: Box<[ExecutionWord]>,
    },
}

#[derive(Debug, PartialEq, Eq)]
struct OwnerProjectionState {
    base_address: usize,
    backing_identity: (usize, usize, usize, usize, usize, usize),
    requested_bytes: usize,
    identity: (RegionOwnerGeneration, TermScopeEpoch),
    descriptor: CanonicalDescriptor,
    direct_words: Box<[(DirectSpace, usize, DirectStartShape, ObjectStorageWord)]>,
    descriptors: Box<[DescriptorProjectionState]>,
    free_cold_slots: Box<[u32]>,
    cold_ages: Box<[HeapObjectAge]>,
}

fn owner_projection_state(owner: &RegionSetOwner) -> OwnerProjectionState {
    let source = LiveB5Source::open(owner).unwrap();
    let mut direct_words = Vec::new();
    for (space, capacity) in [
        (DirectSpace::Young, source.descriptor.young_capacity),
        (DirectSpace::Old, source.descriptor.old_capacity),
    ] {
        direct_words.reserve(capacity);
        for index in 0..capacity {
            direct_words.push((
                space,
                index,
                source.start(space, index).unwrap(),
                source.word(space, index).unwrap(),
            ));
        }
    }
    let mut descriptors = Vec::new();
    for index in 0..source.descriptor.cold_len {
        let (slot, plan, record) = source.record_pointer(index).unwrap();
        if plan.kind == DescriptorRecordKind::Vacant {
            assert!(record.is_vacant());
            descriptors.push(DescriptorProjectionState::Vacant {
                slot: index,
                generation: slot.generation,
                age: slot.age,
                placement: slot.placement,
            });
            continue;
        }
        let one_based_slot = NonZeroU32::new((index + 1) as u32).unwrap();
        let reference = owner.descriptor_reference(one_based_slot).unwrap();
        if reference.kind == DescriptorRecordKind::ResidentFun {
            let descriptor = owner.project_fun_descriptor(reference).unwrap();
            descriptors.push(DescriptorProjectionState::Fun {
                reference,
                module: descriptor.module.clone(),
                function: descriptor.function.clone(),
                creator: descriptor.creator.cloned(),
                environment: descriptor.environment.to_vec().into_boxed_slice(),
                new_uniq: descriptor.new_uniq.copied(),
                arity: descriptor.arity,
                fun_label: descriptor.fun_label,
                index: descriptor.index,
                old_index: descriptor.old_index,
                old_uniq: descriptor.old_uniq,
                carrier: source.record_pointer(index).unwrap().2.fun().carrier,
            });
            continue;
        }
        if reference.kind == DescriptorRecordKind::ResidentLiteralArea {
            let (_, _, record) = source.record_pointer(index).unwrap();
            let area = record.literal_area();
            descriptors.push(DescriptorProjectionState::LiteralArea {
                reference,
                fragment: area.fragment_identity(),
                roots: (0..area.root_count())
                    .map(|root| area.root_coordinate(root).unwrap())
                    .collect(),
                semantic_words: area.original_semantic_words(),
                physical_words: area.original_physical_words(),
            });
            continue;
        }
        descriptors.push(match owner.project_descriptor(reference).unwrap() {
            ResidentDescriptorView::Ref(descriptor) => DescriptorProjectionState::Ref {
                reference,
                identity: descriptor.identity.clone(),
            },
            ResidentDescriptorView::MagicRef(descriptor) => DescriptorProjectionState::MagicRef {
                reference,
                identity: descriptor.identity.clone(),
                payload_address: descriptor
                    .payload
                    .downcast_ref::<u64>()
                    .map(|payload| std::ptr::from_ref(payload).addr())
                    .unwrap_or(0),
            },
            ResidentDescriptorView::Port(descriptor) => DescriptorProjectionState::Port {
                reference,
                identity: descriptor.identity.clone(),
            },
            ResidentDescriptorView::Resource(descriptor) => DescriptorProjectionState::Resource {
                reference,
                identity: descriptor.resource.as_ptr().addr(),
                closed: descriptor.resource.is_closed(),
            },
            ResidentDescriptorView::Pid(descriptor) => DescriptorProjectionState::Pid {
                reference,
                identity: descriptor.identity.clone(),
            },
            ResidentDescriptorView::BinaryLease(descriptor) => {
                DescriptorProjectionState::BinaryLease {
                    reference,
                    payload_address: descriptor.owner().accessible_bytes().as_ptr().addr(),
                    root_identity: descriptor.owner().root_identity(),
                    retained_bytes: descriptor.owner().retained_byte_charge(),
                    generation: descriptor.generation(),
                }
            }
            ResidentDescriptorView::MatchContext(descriptor) => {
                DescriptorProjectionState::MatchContext {
                    reference,
                    source: descriptor.source,
                    bit_position: descriptor.bit_position.get(),
                    bit_end: descriptor.bit_end,
                }
            }
            ResidentDescriptorView::NativeRecord(descriptor) => {
                DescriptorProjectionState::NativeRecord {
                    reference,
                    children: descriptor.children.slots.clone(),
                }
            }
        });
    }
    OwnerProjectionState {
        base_address: b5_families::physical_identity(owner).0,
        backing_identity: b5_families::physical_identity(owner),
        requested_bytes: source.core.requested_bytes(),
        identity: owner.owner_identity().unwrap(),
        descriptor: source.descriptor,
        direct_words: direct_words.into_boxed_slice(),
        descriptors: descriptors.into_boxed_slice(),
        free_cold_slots: source
            .core
            .free_cold_slots
            .as_slice()
            .to_vec()
            .into_boxed_slice(),
        cold_ages: (0..source.descriptor.cold_len)
            .map(|index| source.slot(index).unwrap().age)
            .collect(),
    }
}

fn execution_at(owner: &RegionSetOwner, space: DirectSpace, index: usize) -> ExecutionWord {
    LiveB5Source::open(owner)
        .unwrap()
        .word(space, index)
        .unwrap()
        .decode_execution()
        .unwrap()
}

fn assert_relocated_root_rejection(
    domain: &Domain,
    root: impl FnOnce(&RegionSetOwner) -> ExecutionWord,
    expected: impl FnOnce(&B5RelocationRejection) -> bool,
) {
    let (owner, _) = relocation_fixture(domain);
    let root = root(&owner);
    let roots = vec![root].into_boxed_slice();
    let before = owner_projection_state(&owner);
    let failure = owner
        .grow_stopped(roots, RELOCATION_GROWTH)
        .err()
        .expect("invalid root cannot publish a replacement");
    assert!(expected(&failure.rejection));
    assert_eq!(failure.roots.as_ref(), [root]);
    assert_eq!(owner_projection_state(&failure.owner), before);
    failure.owner.close();
}

#[test]
#[allow(
    clippy::result_large_err,
    reason = "source-preserving refusals return the exact unboxed prepared cohort"
)]
fn stopped_flat_map_update_point_replaces_inserts_and_preserves_no_op() {
    let boundary_descriptor = CanonicalDescriptor {
        young_len: 0,
        young_fragment_words: 0,
        young_survivor_words: 0,
        young_capacity: 0,
        old_len: 0,
        old_capacity: 0,
        cold_len: 0,
        cold_capacity: 0,
    };
    let needed = (1usize << 27) + 1;
    let capacity = RegionSetOwner::term_build_cold_capacity(boundary_descriptor, needed)
        .expect("valid encoded cold geometry remains representable");
    assert!(capacity >= needed);
    assert!(capacity <= MAX_EXECUTION_EXTERNAL_OWNER_SLOT as usize);
    assert!(matches!(
        RegionSetOwner::term_build_cold_capacity(boundary_descriptor, usize::MAX),
        Err(RegionSetTermBuildRejection::Capacity)
    ));
    // Exhaust a real direct tail so the first replacement grows and the
    // following replacement uses its geometric reserve.
    let exhausted_domain = Domain::new();
    let mut exhausted = RegionSetOwner::build_empty(&exhausted_domain.lease).unwrap();
    let fields = [
        ExecutionWord::small(1).unwrap(),
        ExecutionWord::small(10).unwrap(),
    ];
    let mut aliases = Vec::new();
    for _ in 0..2 {
        let map =
            append_canonical_map_fields(&mut exhausted, &exhausted_domain, &mut aliases, &fields);
        aliases.push(map);
    }
    exhausted
        .compact_stopped_roots(
            &exhausted_domain.lease,
            RegionSetCollectionKind::Hibernate,
            &mut aliases,
        )
        .unwrap();
    let mut aliases = [aliases[0], aliases[1]];
    let mut current = aliases[0];
    let key = ExecutionWord::small(1).unwrap();
    let zero_baseline = RegionSetFragmentInstallVHeapBase {
        young_binary_words: 0,
        old_binary_words: 0,
    };
    for (generation, next_value) in [(211, 11), (212, 12)] {
        let before = exhausted
            .root_scan_identity(&exhausted_domain.lease)
            .unwrap();
        let allocation = (
            b5_families::physical_identity(&exhausted),
            exhausted.requested_bytes().unwrap(),
        );
        let value = ExecutionWord::small(next_value).unwrap();
        let receipt = exhausted
            .prepare_map_update_point_receipt(
                &exhausted_domain.lease,
                generation,
                2,
                current,
                3,
                key,
                4,
                value,
                0,
                PreparedMapUpdatePointRoute::FlatReplace {
                    pair: 0,
                    pair_count: 1,
                },
            )
            .unwrap();
        let commit = exhausted
            .install_prepared_map_update_point_with_binary_baseline(
                &exhausted_domain.lease,
                generation,
                vec![aliases[0], aliases[1], current, key, value].into_boxed_slice(),
                receipt,
                None,
                zero_baseline,
            )
            .unwrap();
        let RegionSetMapUpdatePointCommit::Changed {
            rewritten_existing_roots: roots,
            replacement_young_binary_words,
            replacement_old_binary_words,
            retirement_incident,
            ..
        } = commit
        else {
            panic!("changed Flat value must publish")
        };
        let after = exhausted
            .root_scan_identity(&exhausted_domain.lease)
            .unwrap();
        if generation == 211 {
            assert!(!before.same_publication(&after));
        } else {
            assert!(
                before.same_publication(&after),
                "the next Flat update must fit"
            );
            assert_eq!(
                (
                    b5_families::physical_identity(&exhausted),
                    exhausted.requested_bytes().unwrap()
                ),
                allocation
            );
            assert_eq!(roots[0], aliases[0]);
            assert_eq!(roots[1], aliases[1]);
        }
        aliases = [roots[0], roots[1]];
        current = roots[2];
        for alias in aliases {
            assert_eq!(
                resident_map_pairs(&exhausted, alias),
                vec![(key, ExecutionWord::small(10).unwrap())]
            );
        }
        assert_eq!(resident_map_pairs(&exhausted, current), vec![(key, value)]);
        assert_eq!(
            (replacement_young_binary_words, replacement_old_binary_words),
            (0, 0)
        );
        assert!(!retirement_incident);
    }
    let domain = Domain::new();
    let (mut owner, original_source) = canonical_map_owner(
        &domain,
        &[
            ExecutionWord::small(1).unwrap(),
            ExecutionWord::small(10).unwrap(),
            ExecutionWord::small(3).unwrap(),
            ExecutionWord::small(30).unwrap(),
        ],
    );
    // A stopped growth backs both the direct map tail and spare cold slots.
    // Fitting Flat replacements preserve both already admitted reserves.
    let grown = owner
        .grow_stopped_inner(
            Some(&domain.lease),
            Box::new([original_source]),
            B5Growth {
                young_capacity: 64,
                old_capacity: 0,
                cold_capacity: 8,
            },
            RelocationFaultSelector::default(),
        )
        .unwrap_or_else(|failure| panic!("flat reserve: {:?}", failure.rejection));
    owner = grown.owner;
    let source = grown.roots[0];
    let original_identity = owner.owner_identity().unwrap();
    let original_allocation = (
        b5_families::physical_identity(&owner),
        owner.requested_bytes().unwrap(),
    );
    let baseline = RegionSetFragmentInstallVHeapBase {
        young_binary_words: 41,
        old_binary_words: 43,
    };

    let key = ExecutionWord::small(1).unwrap();
    let stored_value = ExecutionWord::small(10).unwrap();

    let no_op = owner
        .prepare_map_update_point_receipt(
            &domain.lease,
            111,
            1,
            source,
            2,
            key,
            3,
            stored_value,
            0,
            PreparedMapUpdatePointRoute::FlatReplace {
                pair: 0,
                pair_count: 2,
            },
        )
        .unwrap();
    let no_op = owner
        .install_prepared_map_update_point(
            &domain.lease,
            111,
            vec![source, source, key, stored_value].into_boxed_slice(),
            no_op,
        )
        .unwrap();
    let RegionSetMapUpdatePointCommit::NoOp {
        rewritten_existing_roots: no_op_roots,
        result_root_ordinal,
    } = no_op
    else {
        panic!("a raw-identical Flat value must preserve the current map")
    };
    assert_eq!(result_root_ordinal, 1);
    assert_eq!(no_op_roots.as_ref(), [source, source, key, stored_value]);

    let changed_value = ExecutionWord::small(11).unwrap();
    let replace = owner
        .prepare_map_update_point_receipt(
            &domain.lease,
            112,
            1,
            source,
            2,
            key,
            3,
            changed_value,
            0,
            PreparedMapUpdatePointRoute::FlatReplace {
                pair: 0,
                pair_count: 2,
            },
        )
        .unwrap();
    let failed = match owner.install_prepared_map_update_point_with_faults(
        &domain.lease,
        112,
        vec![source, source, key, changed_value].into_boxed_slice(),
        replace,
        None,
        Some(baseline),
        &RelocationFaultSelector::selected(RelocationFaultPoint::BeforeSwap),
    ) {
        Ok(_) => panic!("the selected prepublication fault must refuse"),
        Err(failure) => failure,
    };
    assert_eq!(owner.owner_identity().unwrap(), original_identity);
    assert_eq!(
        failed.existing_roots.as_ref(),
        [source, source, key, changed_value]
    );
    let replace = owner
        .install_prepared_map_update_point_with_binary_baseline(
            &domain.lease,
            112,
            failed.existing_roots,
            failed.receipt,
            None,
            baseline,
        )
        .unwrap();
    let RegionSetMapUpdatePointCommit::Changed {
        rewritten_existing_roots: replaced_roots,
        result_root_ordinal,
        replacement_young_binary_words,
        replacement_old_binary_words,
        retirement_incident,
        ..
    } = replace
    else {
        panic!("a changed Flat value must publish one replacement descriptor")
    };
    assert_eq!(result_root_ordinal, 1);
    assert_eq!(owner.owner_identity().unwrap(), original_identity);
    assert_eq!(
        (
            b5_families::physical_identity(&owner),
            owner.requested_bytes().unwrap()
        ),
        original_allocation
    );
    assert_eq!(replaced_roots[0], source);
    assert_eq!(
        (replacement_young_binary_words, replacement_old_binary_words),
        (41, 43)
    );
    assert!(!retirement_incident);
    let decode_small_pairs = |pairs: Vec<(ExecutionWord, ExecutionWord)>| {
        pairs
            .into_iter()
            .map(|(key, value)| {
                let DecodedExecutionWord::Small(key) = key.decode().unwrap() else {
                    panic!("the Flat fixture has small integer keys")
                };
                let DecodedExecutionWord::Small(value) = value.decode().unwrap() else {
                    panic!("the Flat fixture has small integer values")
                };
                (key, value)
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        decode_small_pairs(resident_map_pairs(&owner, source)),
        [(1, 10), (3, 30)]
    );
    assert_eq!(
        decode_small_pairs(resident_map_pairs(&owner, replaced_roots[1])),
        [(1, 11), (3, 30)]
    );

    let inserted_key = ExecutionWord::small(2).unwrap();
    let inserted_value = ExecutionWord::small(20).unwrap();
    let insert = owner
        .prepare_map_update_point_receipt(
            &domain.lease,
            113,
            1,
            replaced_roots[1],
            2,
            inserted_key,
            3,
            inserted_value,
            0,
            PreparedMapUpdatePointRoute::FlatInsert {
                insertion: 1,
                pair_count: 2,
            },
        )
        .unwrap();
    let insert = owner
        .install_prepared_map_update_point_with_binary_baseline(
            &domain.lease,
            113,
            vec![
                replaced_roots[0],
                replaced_roots[1],
                inserted_key,
                inserted_value,
            ]
            .into_boxed_slice(),
            insert,
            None,
            baseline,
        )
        .unwrap();
    let RegionSetMapUpdatePointCommit::Changed {
        rewritten_existing_roots: inserted_roots,
        result_root_ordinal,
        ..
    } = insert
    else {
        panic!("an in-range Flat insertion must publish one replacement descriptor")
    };
    assert_eq!(result_root_ordinal, 1);
    assert_eq!(owner.owner_identity().unwrap(), original_identity);
    assert_eq!(
        (
            b5_families::physical_identity(&owner),
            owner.requested_bytes().unwrap()
        ),
        original_allocation
    );
    assert_eq!(inserted_roots[0], source);
    assert_eq!(
        decode_small_pairs(resident_map_pairs(&owner, inserted_roots[1])),
        [(1, 11), (2, 20), (3, 30)]
    );
    let live = LiveB5Source::open(&owner).unwrap();
    assert_eq!(live.descriptor.cold_capacity, 8);
    assert_eq!(
        b5_families::remaining_cold_slots(&owner),
        live.descriptor.cold_capacity - live.descriptor.cold_len,
    );
    let identity = owner.owner_identity().unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let pid = builder.pid(domain.vm.mint_pid(0, 0).unwrap())?;
        builder.select_result(pid)
    })
    .unwrap()
    .prepare_same_vm_process_term_build_with_transient_pins(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        0,
        0,
    )
    .unwrap();
    let commit = match owner
        .try_install_prepared_term_tail_build(
            &domain.lease,
            &[],
            plan,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap_or_else(|(_, rejection)| panic!("PID append: {rejection:?}"))
    {
        Ok(commit) => commit,
        Err(_) => panic!("preserved resident record backing must fit a PID"),
    };
    assert!(commit.rewritten_existing_roots.is_none());
    assert_eq!(owner.owner_identity().unwrap(), identity);
    assert_eq!(commit.replacement_young_binary_words, 0);
    assert_eq!(commit.replacement_old_binary_words, 0);
    let source = LiveB5Source::open(&owner).unwrap();
    let DecodedExecutionWord::Direct(reference) = inserted_roots[1].decode().unwrap() else {
        panic!("the updated FlatMap has a direct root")
    };
    let (space, start, kind) = source
        .direct_coordinate(reference, RelocationWordLocation::Root(0))
        .unwrap();
    assert_eq!(kind, DirectKind::Boxed);
    let view = DirectMapAllocationView::at(&source, space, start)
        .unwrap()
        .expect("the update publishes a checked direct map head");
    assert_eq!(
        view.kind(),
        DirectMapAllocationKind::FlatMap { pair_count: 3 }
    );
    assert_eq!(
        resident_map_pairs(&owner, inserted_roots[1]),
        vec![
            (ExecutionWord::small(1).unwrap(), changed_value),
            (ExecutionWord::small(2).unwrap(), inserted_value),
            (
                ExecutionWord::small(3).unwrap(),
                ExecutionWord::small(30).unwrap()
            ),
        ]
    );
    owner.close();
}

#[test]
#[allow(
    clippy::result_large_err,
    reason = "source-preserving refusals return the exact unboxed prepared cohort"
)]
fn transaction_local_pin_rewrites_nested_aliases_without_publishing_a_root() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let scalar = PreparedTermBuildPlan::build(0, |builder, _| {
        let value = builder.small(17)?;
        builder.select_result(value)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let before_scalar = owner_projection_state(&owner);
    let foreign = Domain::new();
    let (scalar, rejection) = match owner.try_install_prepared_term_tail_build(
        &foreign.lease,
        &[],
        scalar,
        RegionSetFragmentInstallVHeapBase {
            young_binary_words: 41,
            old_binary_words: 43,
        },
    ) {
        Err(failure) => failure,
        Ok(_) => panic!("foreign lease must refuse before publication"),
    };
    assert!(matches!(
        rejection,
        RegionSetTermBuildRejection::TermDomain(_)
    ));
    assert_eq!(owner_projection_state(&owner), before_scalar);
    let scalar = owner
        .try_install_prepared_term_tail_build(
            &domain.lease,
            &[],
            scalar,
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 41,
                old_binary_words: 43,
            },
        )
        .unwrap_or_else(|(_, rejection)| panic!("scalar refusal: {rejection:?}"))
        .unwrap_or_else(|_| panic!("header-only scalar must fit without moving roots"));
    assert_eq!(scalar.exported_root, ExecutionWord::small(17).unwrap());
    assert!(scalar.rewritten_existing_roots.is_none());
    assert_eq!(scalar.constructed_objects, 0);
    assert_eq!(scalar.constructed_words, 0);
    assert_eq!(scalar.replacement_young_binary_words, 41);
    assert_eq!(scalar.replacement_old_binary_words, 43);
    assert_eq!(owner_projection_state(&owner), before_scalar);
    let initial = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let head = builder.small(7)?;
        let nil = builder.nil()?;
        let list = builder.cons(head, nil)?;
        let outer = builder.tuple(&[list])?;
        builder.select_result(outer)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let outer = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 41,
                old_binary_words: 43,
            },
            initial,
        )
        .unwrap()
        .exported_root;
    let existing = PreparedTermBuildPlan::build(1, |builder, roots| {
        let value = builder.existing(roots.get(0).unwrap())?;
        builder.select_result(value)
    })
    .unwrap()
    .prepare_same_vm_process_term_build_with_transient_pins(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        0,
        1,
    )
    .unwrap();
    let before_existing = owner_projection_state(&owner);
    let existing = owner
        .try_install_prepared_term_tail_build(
            &domain.lease,
            &[outer],
            existing,
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 41,
                old_binary_words: 43,
            },
        )
        .unwrap_or_else(|(_, rejection)| panic!("existing-root refusal: {rejection:?}"))
        .unwrap_or_else(|_| panic!("qualified existing root must fit without copying"));
    assert_eq!(existing.exported_root, outer);
    assert!(existing.rewritten_existing_roots.is_none());
    assert_eq!(owner_projection_state(&owner), before_existing);
    let nested_pin = owner
        .with_owner_term_ref(outer, |outer| {
            outer
                .with_tuple_element(0, |nested| nested.pin().unwrap())
                .unwrap()
                .unwrap()
        })
        .unwrap();
    let stale_pin = owner
        .with_owner_term_ref(outer, |outer| {
            outer
                .with_tuple_element(0, |nested| nested.pin().unwrap())
                .unwrap()
                .unwrap()
        })
        .unwrap();
    let identity = owner.root_scan_identity(&domain.lease).unwrap();
    let combined = owner
        .combine_complete_roots_and_pins(&identity, 0, core::iter::empty(), vec![nested_pin])
        .unwrap();
    assert_eq!(combined.len(), 1);
    let descriptor = LiveB5Source::open_region_set_detach(&owner)
        .unwrap()
        .descriptor;
    // Its header adds a word beyond the available tail; both aliases stay live.
    let alias_arity = (descriptor.young_capacity - descriptor.young_len).max(2);
    let alias_plan = PreparedTermBuildPlan::build(1, |builder, roots| {
        let nested = builder.existing(roots.get(0).unwrap())?;
        let aliases = builder.tuple(&vec![nested; alias_arity])?;
        builder.select_result(aliases)
    })
    .unwrap()
    .prepare_same_vm_process_term_build_with_transient_pins(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        0,
        1,
    )
    .unwrap();
    let before = owner_projection_state(&owner);
    let mut alias_plan = match owner
        .try_install_prepared_term_tail_build(
            &domain.lease,
            &combined,
            alias_plan,
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 41,
                old_binary_words: 43,
            },
        )
        .unwrap_or_else(|(_, rejection)| panic!("tail attempt: {rejection:?}"))
    {
        Ok(_) => panic!("the alias tuple must exceed the remaining append capacity"),
        Err(plan) => plan,
    };
    assert_eq!(owner_projection_state(&owner), before);
    alias_plan.prepend_existing_root_prefix(1).unwrap();
    let combined = [vec![outer], combined.into_vec()]
        .concat()
        .into_boxed_slice();
    let commit = owner
        .install_prepared_term_build(
            &domain.lease,
            combined,
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 41,
                old_binary_words: 43,
            },
            alias_plan,
        )
        .unwrap();
    assert_eq!(commit.replacement_young_binary_words, 41);
    assert_eq!(commit.replacement_old_binary_words, 43);
    assert_eq!(commit.rewritten_existing_roots.as_ref().unwrap().len(), 2);
    owner
        .with_owner_term_ref(commit.exported_root, |aliases| {
            let equal = aliases
                .with_tuple_element(0, |left| {
                    aliases
                        .with_tuple_element(1, |right| left.exact_equal(&right).unwrap())
                        .unwrap()
                        .unwrap()
                })
                .unwrap()
                .unwrap();
            assert!(equal);
            aliases
                .with_tuple_element(0, |list| {
                    list.with_cons(|head, tail| {
                        assert_eq!(head.as_small(), Some(7));
                        assert!(tail.is_nil());
                    })
                    .unwrap()
                    .unwrap();
                })
                .unwrap()
                .unwrap();
        })
        .unwrap();
    let current_identity = owner.root_scan_identity(&domain.lease).unwrap();
    arm_exact_box_overcapacity_fault();
    assert!(matches!(
        owner.combine_complete_roots_and_pin(
            &current_identity,
            1,
            [commit.exported_root].into_iter(),
            stale_pin,
        ),
        Err(RegionSetPinnedTermBatchRejection::Pin {
            rejection: RegionSetPinnedTermRejection::ScopeEpochMismatch,
            ..
        })
    ));
    let current_pin = owner
        .with_owner_term_ref(nil_word(), |value| value.pin().unwrap())
        .unwrap();
    assert!(matches!(
        owner.combine_complete_roots_and_pin(
            &current_identity,
            0,
            core::iter::empty(),
            current_pin
        ),
        Err(RegionSetPinnedTermBatchRejection::Allocation)
    ));
    let descriptor = LiveB5Source::open(&owner).unwrap().descriptor;
    let grown = owner
        .grow_stopped_inner(
            Some(&domain.lease),
            Box::new([commit.exported_root]),
            B5Growth {
                young_capacity: descriptor.young_capacity + 16,
                old_capacity: descriptor.old_capacity,
                cold_capacity: descriptor.cold_capacity,
            },
            RelocationFaultSelector::default(),
        )
        .unwrap_or_else(|failure| panic!("tuple reserve: {:?}", failure.rejection));
    owner = grown.owner;
    let retained = grown.roots[0];
    let pin = owner
        .with_owner_term_ref(retained, |term| term.pin().unwrap())
        .unwrap();
    let identity = owner.root_scan_identity(&domain.lease).unwrap();
    let local = owner
        .combine_complete_roots_and_pins(&identity, 0, core::iter::empty(), vec![pin])
        .unwrap();
    let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
        let captured = builder.existing(roots.get(0).unwrap())?;
        let result = builder.tuple(&[captured, captured])?;
        builder.select_result(result)
    })
    .unwrap()
    .prepare_same_vm_process_term_build_with_transient_pins(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        0,
        1,
    )
    .unwrap();
    let before = owner.owner_identity().unwrap();
    let appended = match owner
        .try_install_prepared_term_tail_build(
            &domain.lease,
            &local,
            plan,
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 41,
                old_binary_words: 43,
            },
        )
        .unwrap_or_else(|(_, rejection)| panic!("tuple append: {rejection:?}"))
    {
        Ok(commit) => commit,
        Err(_) => panic!("the reserved tuple tail must fit"),
    };
    assert!(appended.rewritten_existing_roots.is_none());
    assert_eq!(owner.owner_identity().unwrap(), before);
    assert_eq!(appended.replacement_young_binary_words, 41);
    assert_eq!(appended.replacement_old_binary_words, 43);
    owner
        .with_owner_term_ref(appended.exported_root, |tuple| {
            for index in 0..2 {
                tuple
                    .with_tuple_element(index, |child| assert_eq!(child.word, retained))
                    .unwrap()
                    .unwrap();
            }
        })
        .unwrap();
    // The direct FlatMap result needs eight young words: its head, key tuple,
    // and two values. The retained pin stays in place while that tail fits.
    let descriptor = LiveB5Source::open(&owner).unwrap().descriptor;
    let tuple = appended.exported_root;
    assert!(
        descriptor.young_capacity - descriptor.young_len >= 8,
        "the reserved direct tail fits the complete FlatMap allocation"
    );
    let pin = owner
        .with_owner_term_ref(retained, |term| term.pin().unwrap())
        .unwrap();
    let identity = owner.root_scan_identity(&domain.lease).unwrap();
    let local = owner
        .combine_complete_roots_and_pins(&identity, 0, core::iter::empty(), vec![pin])
        .unwrap();
    let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
        let value = builder.existing(roots.get(0).unwrap())?;
        let first = builder.small(1)?;
        let second = builder.small(2)?;
        let map = builder
            .canonical_map_from_destination_ordered_roots(&[(first, value), (second, value)])?;
        builder.select_result(map)
    })
    .unwrap()
    .prepare_same_vm_process_term_build_with_transient_pins(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        0,
        1,
    )
    .unwrap();
    let base = RegionSetFragmentInstallVHeapBase {
        young_binary_words: 41,
        old_binary_words: 43,
    };
    let before = owner_projection_state(&owner);
    let before_identity = owner.owner_identity().unwrap();
    let map = match owner
        .try_install_prepared_term_tail_build(&domain.lease, &local, plan, base)
        .unwrap_or_else(|(_, rejection)| panic!("map append: {rejection:?}"))
    {
        Ok(commit) => commit,
        Err(_) => panic!("the reserved direct map tail must fit"),
    };
    assert!(map.rewritten_existing_roots.is_none());
    assert_eq!(owner.owner_identity().unwrap(), before_identity);
    assert_eq!(map.constructed_words, 8);
    assert_eq!(map.replacement_young_binary_words, 41);
    assert_eq!(map.replacement_old_binary_words, 43);
    let after = owner_projection_state(&owner);
    assert_eq!(after.base_address, before.base_address);
    assert_eq!(after.requested_bytes, before.requested_bytes);
    assert_eq!(after.direct_words.len(), before.direct_words.len());
    assert_eq!(
        &after.direct_words[..before.descriptor.young_len],
        &before.direct_words[..before.descriptor.young_len]
    );
    assert_eq!(after.descriptor.young_len, before.descriptor.young_len + 8);
    assert_eq!(after.descriptor.cold_len, before.descriptor.cold_len);
    assert_eq!(
        after.direct_words[before.descriptor.young_len].2,
        DirectStartShape::Boxed
    );
    assert_eq!(
        after.direct_words[before.descriptor.young_len + 5].2,
        DirectStartShape::Boxed,
        "the FlatMap keeps its actual direct key tuple"
    );
    let source = LiveB5Source::open(&owner).unwrap();
    let DecodedExecutionWord::Direct(reference) = map.exported_root.decode().unwrap() else {
        panic!("the ordered result is a direct FlatMap")
    };
    let (space, start, kind) = source
        .direct_coordinate(reference, RelocationWordLocation::Root(0))
        .unwrap();
    assert_eq!(kind, DirectKind::Boxed);
    let view = DirectMapAllocationView::at(&source, space, start)
        .unwrap()
        .expect("the result has a checked direct map allocation");
    assert_eq!(
        view.kind(),
        DirectMapAllocationKind::FlatMap { pair_count: 2 }
    );
    owner
        .with_owner_term_ref(map.exported_root, |map| {
            let mut pairs = Vec::new();
            assert_eq!(
                map.visit_map_entries(|key, value| {
                    pairs.push((key.word, value.word));
                    true
                })
                .unwrap(),
                Some(2)
            );
            assert_eq!(
                pairs,
                [
                    (ExecutionWord::small(1).unwrap(), retained),
                    (ExecutionWord::small(2).unwrap(), retained),
                ]
            );
        })
        .unwrap();
    owner
        .with_owner_term_ref(tuple, |tuple| {
            for index in 0..2 {
                tuple
                    .with_tuple_element(index, |child| assert_eq!(child.word, retained))
                    .unwrap()
                    .unwrap();
            }
        })
        .unwrap();
    owner.close();
}

/// Withdraw a workspace in one step; refusal returns the intact source.
#[allow(
    clippy::result_large_err,
    reason = "refusal preserves exact semantic progress"
)]
fn withdraw_semantic_workspace(
    workspace: PreparedLexicalSemanticWorkspace,
    owner: &RegionSetOwner,
    lease: &SchedulerTermLease,
) -> Result<
    PreparedLexicalSemanticWorkspaceTransfer,
    (
        RegionSetSemanticWorkspaceTransferRejection,
        PreparedLexicalSemanticWorkspace,
    ),
> {
    match workspace.prepare_owner_transfer_storage(owner, lease) {
        Ok(storage) => Ok(workspace.into_prepared_owner_transfer(storage)),
        Err(rejection) => Err((rejection, workspace)),
    }
}

/// Rejoin a workspace in one step; refusal returns the intact custody.
#[allow(
    clippy::result_large_err,
    reason = "refusal preserves exact semantic custody"
)]
fn rejoin_semantic_workspace(
    transfer: PreparedLexicalSemanticWorkspaceTransfer,
    owner: &RegionSetOwner,
    lease: &SchedulerTermLease,
) -> Result<
    PreparedLexicalSemanticWorkspace,
    (
        RegionSetSemanticWorkspaceTransferRejection,
        PreparedLexicalSemanticWorkspaceTransfer,
    ),
> {
    match transfer.prepare_owner_restore_storage(owner, lease) {
        Ok(storage) => Ok(transfer.into_prepared_owner_restore(storage)),
        Err(rejection) => Err((rejection, transfer)),
    }
}

fn custody_selection(
    owner: &RegionSetOwner,
    lease: &SchedulerTermLease,
    word: ExecutionWord,
    qualification: &Arc<ModuleLiteralSourceQualification>,
) -> PreparedGetMapElementsSelectionState {
    let pin = owner
        .with_owner_term_ref(word, |value| value.pin().unwrap())
        .unwrap();
    PreparedGetMapElementsSelectionState {
        expected: 2,
        identity: Some(owner.root_scan_identity(lease).unwrap()),
        qualification: Some(Arc::clone(qualification)),
        matches: Default::default(),
        values: vec![PreparedGetMapElementsValueSelection::Resident(pin)],
    }
}

fn custody_direct_schedule(parent_role: usize) -> PreparedMapUpdateResidentMapScheduleIn<Seated> {
    PreparedMapUpdateResidentMapScheduleIn {
        parent_role,
        selected: None,
        physical: None,
        canonical: None,
        order_semantic: PreparedLexicalSemanticWorkspace::new(),
    }
}

/// A candidate workspace whose main and Direct-order lexical workspaces each
/// hold one resident pin.
fn custody_candidate_workspace(
    owner: &RegionSetOwner,
    lease: &SchedulerTermLease,
    word: ExecutionWord,
    qualification: &Arc<ModuleLiteralSourceQualification>,
    map_schedules: usize,
) -> PreparedMapUpdateCandidateSemanticWorkspace {
    let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
    workspace.receipt_update_generation = Some(3);
    workspace.resident_publication = Some(owner.root_scan_identity(lease).unwrap());
    workspace
        .semantic
        .hash_tasks
        .push(OtpHashTask::RootValue(OtpHashValueLocation::Source(
            PreparedLexicalSemanticValueLocus::Root,
        )));
    workspace.semantic.get_map_elements =
        Some(custody_selection(owner, lease, word, qualification));
    for index in 0..map_schedules {
        let mut schedule = custody_direct_schedule(11 + index);
        schedule
            .order_semantic
            .hash_tasks
            .push(OtpHashTask::RootValue(OtpHashValueLocation::Source(
                PreparedLexicalSemanticValueLocus::RootedRole(index),
            )));
        schedule.order_semantic.get_map_elements =
            Some(custody_selection(owner, lease, word, qualification));
        workspace.map_schedules.push(schedule);
        workspace.map_schedule_indices.insert(11 + index, index);
    }
    workspace
}

fn assert_foreign_owner_refusal<T>(result: Result<T, RegionSetSemanticWorkspaceTransferRejection>) {
    assert!(matches!(
        result.err(),
        Some(RegionSetSemanticWorkspaceTransferRejection::Root(
            RegionRootValidationRejection::OwnerGenerationMismatch { .. }
        ))
    ));
}

fn assert_restored_candidate_workspace(
    workspace: &PreparedMapUpdateCandidateSemanticWorkspace,
    owner: &RegionSetOwner,
    word: ExecutionWord,
    qualification: &Arc<ModuleLiteralSourceQualification>,
) {
    assert_eq!(workspace.receipt_update_generation, Some(3));
    assert!(matches!(
        workspace.semantic.hash_tasks.last(),
        Some(OtpHashTask::RootValue(OtpHashValueLocation::Source(
            PreparedLexicalSemanticValueLocus::Root
        )))
    ));
    assert_eq!(workspace.map_schedules.len(), 1);
    assert_eq!(workspace.map_schedules[0].parent_role, 11);
    assert_eq!(workspace.map_schedule_indices.get(&11), Some(&0));
    assert!(matches!(
        workspace.map_schedules[0].order_semantic.hash_tasks.last(),
        Some(OtpHashTask::RootValue(OtpHashValueLocation::Source(
            PreparedLexicalSemanticValueLocus::RootedRole(0)
        )))
    ));
    for selection in [
        workspace.semantic.get_map_elements.as_ref().unwrap(),
        workspace.map_schedules[0]
            .order_semantic
            .get_map_elements
            .as_ref()
            .unwrap(),
    ] {
        assert!(Arc::ptr_eq(
            selection.qualification.as_ref().unwrap(),
            qualification
        ));
        assert_eq!(selection.values.len(), 1);
        let PreparedGetMapElementsValueSelection::Resident(pin) = &selection.values[0] else {
            panic!("original selected pin must survive");
        };
        owner
            .with_owner_pinned_term_ref_pair(pin, word, |left, right| {
                assert!(left.exact_equal(&right).unwrap());
            })
            .unwrap();
    }
}

fn custody_batch(
    owner: &RegionSetOwner,
    lease: &SchedulerTermLease,
    word: ExecutionWord,
    qualification: &Arc<ModuleLiteralSourceQualification>,
    imported: usize,
) -> PreparedGetMapElementsSelectionBatch {
    let pin = owner
        .with_owner_term_ref(word, |value| value.pin().unwrap())
        .unwrap();
    let mut values = vec![PreparedGetMapElementsValueSelection::Resident(pin)];
    for index in 0..imported {
        values.push(PreparedGetMapElementsValueSelection::Imported(
            PersistentMapPairRoot::Inline(PortableImmediate::small(index as i64).unwrap()),
        ));
    }
    PreparedGetMapElementsSelectionBatch {
        identity: owner.root_scan_identity(lease).unwrap(),
        qualification: Arc::clone(qualification),
        values,
    }
}

fn assert_restored_batch(
    batch: &PreparedGetMapElementsSelectionBatch,
    owner: &RegionSetOwner,
    word: ExecutionWord,
    qualification: &Arc<ModuleLiteralSourceQualification>,
) {
    assert!(Arc::ptr_eq(&batch.qualification, qualification));
    assert_eq!(batch.values.len(), 2);
    let PreparedGetMapElementsValueSelection::Resident(pin) = &batch.values[0] else {
        panic!("original selected pin must survive");
    };
    owner
        .with_owner_pinned_term_ref_pair(pin, word, |left, right| {
            assert!(left.exact_equal(&right).unwrap());
        })
        .unwrap();
    assert!(matches!(
        &batch.values[1],
        PreparedGetMapElementsValueSelection::Imported(PersistentMapPairRoot::Inline(root))
            if root.as_small() == Some(0)
    ));
}

fn direct_detach_fixture(domain: &Domain) -> (RegionSetOwner, ExecutionWord) {
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: direct_input(4, DirectStartShape::Boxed),
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            descriptor_capacity: 0,
        },
    )
    .unwrap();
    let root = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    (owner, root)
}

/// Advance a detach session one bounded step; false once it is Ready.
fn step_fragment_detach_session_for_test(
    owner: &RegionSetOwner,
    lease: &SchedulerTermLease,
    session: &mut RegionSetFragmentDetachSession,
) -> bool {
    match owner
        .advance_fragment_root_batch_detach(lease, session)
        .result
    {
        Ok(RegionSetFragmentDetachProgress::Pending) => true,
        Ok(RegionSetFragmentDetachProgress::Ready) => false,
        Err(rejection) => panic!("direct detach failed: {rejection:?}"),
    }
}

fn start_midway_detach_session(
    owner: &RegionSetOwner,
    lease: &SchedulerTermLease,
    root: ExecutionWord,
) -> RegionSetFragmentDetachSession {
    let mut session = owner
        .start_fragment_root_batch_detach(lease, vec![root])
        .unwrap();
    for _ in 0..16_384 {
        if session.core[0]
            .traversal
            .as_ref()
            .is_some_and(|traversal| traversal.root_cursor == 1 && !traversal.work.is_empty())
        {
            return session;
        }
        assert!(step_fragment_detach_session_for_test(
            owner,
            lease,
            &mut session
        ));
    }
    panic!("the direct root has no bounded child work");
}

fn detach_progress_marker(session: &RegionSetFragmentDetachSession) -> (usize, usize, usize) {
    let traversal = session.core[0].traversal.as_ref();
    (
        traversal.map_or(0, |traversal| traversal.root_cursor),
        traversal.map_or(0, |traversal| traversal.nodes.len()),
        traversal.map_or(0, |traversal| traversal.work.len()),
    )
}

fn portable_hash_fixture(domain: &Domain) -> (RegionSetOwner, ExecutionWord) {
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let mut roots = Vec::new();
    let pairs = (0..33).map(|key| (key, key * 10)).collect::<Vec<_>>();
    let index = map_semantic::append_canonical_direct_map(&mut owner, domain, &mut roots, &pairs);
    (owner, roots[index])
}

/// Advance a portable-hash session until `done`, returning the hash if it
/// finished first.
fn advance_portable_hash_until_for_test(
    owner: &RegionSetOwner,
    lease: &SchedulerTermLease,
    session: &mut RegionSetPortableHashSession,
    done: impl Fn(&RegionSetPortableHashSession) -> bool,
) -> Option<u32> {
    for _ in 0..32_768 {
        if done(session) {
            return None;
        }
        match owner
            .advance_portable_hash_session(lease, session, 1)
            .unwrap()
        {
            RegionSetPortableHashProgress::Pending { .. } => {}
            RegionSetPortableHashProgress::NeedCapacity { need, .. } => {
                session.try_reserve_capacity(need).unwrap();
            }
            RegionSetPortableHashProgress::NeedResidentSemanticRoot {
                placeholder_prepared: false,
                ..
            } => {}
            RegionSetPortableHashProgress::NeedResidentSemanticRoot {
                frame,
                need,
                placeholder_prepared: true,
                ..
            } => owner
                .fulfill_portable_hash_resident_semantic_root(lease, session, frame, &need)
                .unwrap(),
            RegionSetPortableHashProgress::Ready { hash, .. } => return Some(hash),
        }
    }
    panic!("resident portable hash did not remain bounded");
}

fn start_midway_portable_hash_session(
    owner: &RegionSetOwner,
    lease: &SchedulerTermLease,
    source: ExecutionWord,
) -> RegionSetPortableHashSession {
    let mut session = owner
        .start_portable_hash_session(lease, source, RegionSetPortableHashAlgorithm::Hash2)
        .unwrap();
    assert!(
        advance_portable_hash_until_for_test(owner, lease, &mut session, |session| {
            !session.maps.is_empty()
        })
        .is_none(),
        "the fixture suspends a resident map frame before finishing"
    );
    // Give the suspended frame a resident pin to carry.
    session.maps[0].workspace.semantic.get_map_elements = Some(custody_selection(
        owner,
        lease,
        source,
        &ModuleLiteralSourceQualification::new(),
    ));
    session
}

fn portable_hash_progress_marker(
    session: &RegionSetPortableHashSession,
) -> (usize, usize, bool, bool) {
    (
        session.maps.len(),
        session.descendants.len(),
        session.root_count() == 0,
        session.maps.iter().any(|frame| frame.ready),
    )
}

// Buffer-identity probes. Only these helpers know how the preadmitted
// conversion storage is laid out.

type CandidateBuffers = (*const (), Vec<*const ()>, *const ());

fn selection_values_pointer(workspace: &PreparedLexicalSemanticWorkspace) -> *const () {
    let empty = Vec::<PreparedGetMapElementsValueSelection>::new();
    workspace.get_map_elements.as_ref().map_or_else(
        || empty.as_ptr().cast(),
        |selection| selection.values.as_ptr().cast(),
    )
}

fn candidate_storage_buffers<D: PinCustody>(
    storage: &PreparedMapUpdateCandidateSemanticWorkspaceStorage<D>,
) -> CandidateBuffers {
    (
        storage.semantic.0.as_ptr().cast(),
        storage
            .schedule_semantics
            .iter()
            .map(|values| values.0.as_ptr().cast())
            .collect(),
        storage.map_schedules.as_ptr().cast(),
    )
}

fn candidate_workspace_buffers(
    workspace: &PreparedMapUpdateCandidateSemanticWorkspace,
) -> CandidateBuffers {
    (
        selection_values_pointer(&workspace.semantic),
        workspace
            .map_schedules
            .iter()
            .map(|schedule| selection_values_pointer(schedule.order_semantic()))
            .collect(),
        workspace.map_schedules.as_ptr().cast(),
    )
}

fn portable_hash_storage_buffers(
    storage: &RegionSetPortableHashSessionOwnerRestoreStorage,
) -> (*const (), Vec<CandidateBuffers>) {
    (
        storage.frames_pointer_for_test(),
        storage
            .workspaces_for_test()
            .iter()
            .map(candidate_storage_buffers)
            .collect(),
    )
}

fn portable_hash_session_buffers(
    session: &RegionSetPortableHashSession,
) -> (*const (), Vec<CandidateBuffers>) {
    (
        session.maps.as_ptr().cast(),
        session
            .maps
            .iter()
            .map(|frame| candidate_workspace_buffers(&frame.workspace))
            .collect(),
    )
}

fn built_binary_snapshot(owner: &RegionSetOwner, root: ExecutionWord) -> (Vec<u8>, bool) {
    let source = LiveB5Source::open(owner).unwrap();
    let DecodedExecutionWord::Direct(reference) = root.decode().unwrap() else {
        panic!("a built binary is one direct boxed window");
    };
    let (space, index, kind) = source
        .direct_coordinate(reference, RelocationWordLocation::Root(0))
        .unwrap();
    assert_eq!(kind, DirectKind::Boxed);
    let header = match source.word(space, index).unwrap().decode_control().unwrap() {
        ObjectStorageControl::Header(header) => header,
        _ => panic!("a built binary starts with its object header"),
    };
    assert_eq!(header.kind(), ObjectKind::Binary);
    let window = source.validate_binary_window(space, index, header).unwrap();
    let byte_len = usize::try_from(window.bit_len / 8).unwrap();
    match window.lease {
        None => {
            let data_words = byte_len.div_ceil(BEAM_WORD_BYTES);
            let mut bytes = Vec::with_capacity(data_words * BEAM_WORD_BYTES);
            for data_index in 0..data_words {
                bytes.extend_from_slice(
                    &source
                        .word(space, index + 3 + data_index)
                        .unwrap()
                        .raw()
                        .to_be_bytes(),
                );
            }
            bytes.truncate(byte_len);
            (bytes, false)
        }
        Some(lease) => {
            let (_, plan, record) = source.record_pointer(lease.slot_index).unwrap();
            assert_eq!(plan.kind, DescriptorRecordKind::ResidentBinaryLease);
            let descriptor = record.binary_lease();
            (descriptor.owner().accessible_bytes().to_vec(), true)
        }
    }
}

fn built_bitstring_snapshot(
    owner: &RegionSetOwner,
    root: ExecutionWord,
) -> (ObjectKind, u64, Vec<u8>, bool) {
    let source = LiveB5Source::open(owner).unwrap();
    let DecodedExecutionWord::Direct(reference) = root.decode().unwrap() else {
        panic!("a built bitstring is one direct boxed window");
    };
    let (space, index, kind) = source
        .direct_coordinate(reference, RelocationWordLocation::Root(0))
        .unwrap();
    assert_eq!(kind, DirectKind::Boxed);
    let header = match source.word(space, index).unwrap().decode_control().unwrap() {
        ObjectStorageControl::Header(header) => header,
        _ => panic!("a built bitstring starts with its object header"),
    };
    let window = source.validate_binary_window(space, index, header).unwrap();
    let byte_len = usize::try_from(window.bit_len.div_ceil(8)).unwrap();
    let (bytes, leased) = match window.lease {
        None => {
            let data_words = usize::try_from(window.bit_len.div_ceil(64)).unwrap();
            let mut bytes = Vec::with_capacity(data_words * BEAM_WORD_BYTES);
            for data_index in 0..data_words {
                bytes.extend_from_slice(
                    &source
                        .word(space, index + 3 + data_index)
                        .unwrap()
                        .raw()
                        .to_be_bytes(),
                );
            }
            bytes.truncate(byte_len);
            (bytes, false)
        }
        Some(lease) => {
            let (_, plan, record) = source.record_pointer(lease.slot_index).unwrap();
            assert_eq!(plan.kind, DescriptorRecordKind::ResidentBinaryLease);
            let descriptor = record.binary_lease();
            (descriptor.owner().accessible_bytes().to_vec(), true)
        }
    };
    (header.kind(), window.bit_len, bytes, leased)
}

fn install_placeholder_writer(
    domain: &Domain,
    owner: &mut RegionSetOwner,
    payload: OwnedBitstringBytes,
    mode: Option<RegionSetWritableAppendMode>,
) -> ExecutionWord {
    let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let writer = match mode {
            Some(mode) => builder.active_writable_from_placeholder(&payload, mode)?,
            None => builder.fresh_writable_from_placeholder(&payload)?,
        };
        builder.select_result(writer)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_atom| -> Result<AtomIndex, core::convert::Infallible> {
            unreachable!("a placeholder writer contains no atoms")
        },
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
}

fn active_writable_state(
    owner: &RegionSetOwner,
    root: ExecutionWord,
) -> (Option<u64>, u64, bool, bool, usize, Vec<u8>) {
    let source = LiveB5Source::open(owner).unwrap();
    let DecodedExecutionWord::Direct(reference) = root.decode().unwrap() else {
        panic!("the writable fixture root must stay direct")
    };
    let (space, index, kind) = source
        .direct_coordinate(reference, RelocationWordLocation::Root(0))
        .unwrap();
    assert_eq!(kind, DirectKind::Boxed);
    let header = match source.word(space, index).unwrap().decode_control().unwrap() {
        ObjectStorageControl::Header(header) => header,
        _ => panic!("the writable fixture root starts with an object header"),
    };
    let window = source.validate_binary_window(space, index, header).unwrap();
    let lease = window.lease.expect("the writable fixture stays leased");
    let (_, plan, record) = source.record_pointer(lease.slot_index).unwrap();
    assert_eq!(plan.kind, DescriptorRecordKind::ResidentBinaryLease);
    let descriptor = record.binary_lease();
    (
        window.active_writable_epoch,
        descriptor.writable_epoch(),
        descriptor.writable_active(),
        window
            .active_writable_epoch
            .is_some_and(|epoch| descriptor.admits_writer_epoch(epoch)),
        descriptor.owner().retained_byte_charge(),
        descriptor.owner().accessible_bytes().to_vec(),
    )
}

fn resume_activated_equality(
    owner: &RegionSetOwner,
    workspace: &mut PreparedLexicalSemanticWorkspace,
    resident: ExecutionWord,
    cohort: &crate::ActivatedModuleLiteralCohort,
    purpose: PreparedLexicalSemanticPurpose,
    work_budget: usize,
) -> Result<PreparedLexicalSemanticWorkspaceProgress, PreparedLexicalSemanticWorkspaceFailure> {
    let role = cohort.roles().first().expect("the fixture has one role");
    let selected = cohort
        .select_role(role)
        .expect("the role belongs to its exact cohort");
    let capability = cohort.lexical_semantic_capability();
    selected
        .with_term_ref(|activated| {
            owner.start_or_resume_lexical_semantic_pair(
                workspace,
                &capability,
                purpose,
                PreparedLexicalSemanticOperandRef::Resident(resident),
                PreparedLexicalSemanticOperandRef::Activated(&activated),
                work_budget,
            )
        })
        .expect("the activated fixture projects through its prepared forest")
}

fn finish_activated_order(
    owner: &RegionSetOwner,
    cohort: &crate::ActivatedModuleLiteralCohort,
    left_index: usize,
    right_index: usize,
    purpose: PreparedLexicalSemanticPurpose,
    work_budget: usize,
) -> (core::cmp::Ordering, usize) {
    let left = cohort
        .roles()
        .get(left_index)
        .and_then(|role| cohort.select_role(role))
        .expect("the left loader key belongs to the activated cohort");
    let right = cohort
        .roles()
        .get(right_index)
        .and_then(|role| cohort.select_role(role))
        .expect("the right loader key belongs to the activated cohort");
    let capability = cohort.lexical_semantic_capability();
    let mut workspace = PreparedLexicalSemanticWorkspace::new();
    workspace.try_reserve_pair_capacity(8, 4).unwrap();
    let mut pending = 0_usize;
    loop {
        let progress = left
            .with_term_ref(|left| {
                right.with_term_ref(|right| {
                    owner.start_or_resume_lexical_semantic_pair(
                        &mut workspace,
                        &capability,
                        purpose,
                        PreparedLexicalSemanticOperandRef::Activated(&left),
                        PreparedLexicalSemanticOperandRef::Activated(&right),
                        work_budget,
                    )
                })
            })
            .unwrap()
            .unwrap()
            .unwrap();
        match progress {
            PreparedLexicalSemanticWorkspaceProgress::Pending { .. } => pending += 1,
            PreparedLexicalSemanticWorkspaceProgress::NeedCapacity { .. } => {
                workspace.try_reserve_pending_pair_capacity().unwrap();
            }
            PreparedLexicalSemanticWorkspaceProgress::Ready {
                result: PreparedLexicalSemanticResult::Ordering(order),
                ..
            } => return (order, pending),
            PreparedLexicalSemanticWorkspaceProgress::Ready { result, .. } => {
                panic!("loader key ordering returned {result:?}")
            }
        }
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "the fixture drives distinct candidate, resident-root and activated-source roles through the production boundary"
)]
fn try_finish_map_update_semantic_pair_for_test(
    owner: &RegionSetOwner,
    lease: &SchedulerTermLease,
    capability: &crate::ActivatedModuleLiteralSemanticCapability<'_>,
    generation: u64,
    workspace: &mut PreparedMapUpdateCandidateSemanticWorkspace,
    roots: &mut Vec<ExecutionWord>,
    purpose: PreparedLexicalSemanticPurpose,
    left_role: usize,
    right_role: usize,
    work_budget: usize,
) -> Result<PreparedLexicalSemanticResult, PreparedMapUpdateCandidateSemanticFailure> {
    let mut calls = 0_usize;
    let mut saw_multiple_work = false;
    loop {
        calls += 1;
        assert!(
            calls <= 4_096,
            "map-update semantic pair did not remain bounded"
        );
        let progress = owner.start_or_resume_map_update_semantic_pair(
            lease,
            generation,
            workspace,
            PreparedMapUpdateResidentRootSet::new(roots, &[]),
            capability,
            purpose,
            PreparedLexicalSemanticOperandRef::Resident(roots[left_role]),
            Some(left_role),
            None,
            PreparedLexicalSemanticOperandRef::Resident(roots[right_role]),
            Some(right_role),
            None,
            work_budget,
        )?;
        let work_charged = match &progress {
            PreparedMapUpdateCandidateSemanticProgress::Pending { work_charged }
            | PreparedMapUpdateCandidateSemanticProgress::NeedPairCapacity {
                work_charged, ..
            }
            | PreparedMapUpdateCandidateSemanticProgress::NeedResidentIdentityCapacity {
                work_charged,
            }
            | PreparedMapUpdateCandidateSemanticProgress::NeedMapScheduleCapacity {
                work_charged,
            }
            | PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRoot {
                work_charged,
                ..
            }
            | PreparedMapUpdateCandidateSemanticProgress::RetireDuplicateResidentRoot {
                work_charged,
                ..
            }
            | PreparedMapUpdateCandidateSemanticProgress::Ready { work_charged, .. }
            | PreparedMapUpdateCandidateSemanticProgress::ReadyMembership {
                work_charged, ..
            }
            | PreparedMapUpdateCandidateSemanticProgress::ReadyOrder { work_charged, .. } => {
                *work_charged
            }
            other => panic!("map-update semantic pair returned {other:?}"),
        };
        assert!(work_charged <= work_budget);
        if work_budget == 1 {
            let expected = usize::from(matches!(
                &progress,
                PreparedMapUpdateCandidateSemanticProgress::Pending { .. }
                    | PreparedMapUpdateCandidateSemanticProgress::Ready { .. }
                    | PreparedMapUpdateCandidateSemanticProgress::ReadyMembership { .. }
                    | PreparedMapUpdateCandidateSemanticProgress::ReadyOrder { .. }
            ));
            assert_eq!(work_charged, expected);
        }
        saw_multiple_work |= work_charged > 1;
        if matches!(
            &progress,
            PreparedMapUpdateCandidateSemanticProgress::Ready { .. }
                | PreparedMapUpdateCandidateSemanticProgress::ReadyMembership { .. }
                | PreparedMapUpdateCandidateSemanticProgress::ReadyOrder { .. }
        ) && work_budget > 1
        {
            assert!(
                saw_multiple_work,
                "wide budget must advance multiple semantic steps"
            );
        }
        match progress {
            PreparedMapUpdateCandidateSemanticProgress::Pending { work_charged: _ } => {}
            PreparedMapUpdateCandidateSemanticProgress::NeedPairCapacity {
                work_charged: _,
                ..
            } => workspace.try_reserve_pending_pair_capacity().unwrap(),
            PreparedMapUpdateCandidateSemanticProgress::NeedResidentIdentityCapacity {
                work_charged: _,
            } => workspace
                .try_reserve_pending_resident_identity_capacity()
                .unwrap(),
            PreparedMapUpdateCandidateSemanticProgress::NeedMapScheduleCapacity {
                work_charged: _,
            } => workspace
                .try_reserve_pending_map_schedule_capacity()
                .unwrap(),
            PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRoot {
                work_charged: _,
                need,
            } => {
                let mut child = ExecutionWord::nil();
                owner
                    .fulfill_map_update_resident_semantic_root(
                        lease,
                        roots[need.source_role()],
                        generation,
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
                work_charged: _,
                duplicate_role,
                ..
            } => {
                assert_eq!(duplicate_role + 1, roots.len());
                roots.pop();
            }
            PreparedMapUpdateCandidateSemanticProgress::Ready {
                work_charged: _,
                equal,
            } => return Ok(PreparedLexicalSemanticResult::Equality(equal)),
            PreparedMapUpdateCandidateSemanticProgress::ReadyMembership {
                work_charged: _,
                selected,
            } => return Ok(PreparedLexicalSemanticResult::Membership(selected)),
            PreparedMapUpdateCandidateSemanticProgress::ReadyOrder {
                work_charged: _,
                order,
            } => return Ok(PreparedLexicalSemanticResult::Ordering(order)),
            other => panic!("map-update semantic pair returned {other:?}"),
        }
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "the fixture retains each snapshot generation, entry, role and complete root inventory independently"
)]
fn finish_resident_snapshot_entry_for_test(
    owner: &mut RegionSetOwner,
    lease: &SchedulerTermLease,
    capability: &crate::ActivatedModuleLiteralSemanticCapability<'_>,
    generation: u64,
    workspace: &mut PreparedMapUpdateCandidateSemanticWorkspace,
    roots: &mut Vec<ExecutionWord>,
    position: usize,
    direction: RegionSetPersistentMapSnapshotDirection,
    role: RegionSetPersistentMapSnapshotRole,
    order: PreparedResidentMapSnapshotOrder,
    check_rejected_bind: &mut bool,
    collected_pending_need: &mut bool,
) -> PreparedResidentMapSnapshotProgress {
    for _ in 0..4_096 {
        match owner
            .start_or_resume_resident_map_snapshot(
                lease,
                generation,
                workspace,
                PreparedMapUpdateResidentRootSet::new(roots, &[]),
                capability,
                0,
                position,
                direction,
                role,
                order,
                1,
            )
            .unwrap()
        {
            PreparedResidentMapSnapshotProgress::Pending { work_charged }
                if workspace.direct_snapshots_for_test().next().is_some() =>
            {
                assert!((1..=64).contains(&work_charged));
                let sorting_comparison =
                    workspace
                        .direct_snapshots_for_test()
                        .last()
                        .is_some_and(|snapshot| {
                            snapshot.order == PreparedResidentMapSnapshotOrder::ExactKey
                                && matches!(
                                    &snapshot.phase,
                                    ResidentMapSchedulePhase::Sort(sort)
                                        if sort.compare.is_some()
                                )
                        });
                if !*collected_pending_need && sorting_comparison {
                    let sort_progress = workspace
                        .direct_snapshots_for_test()
                        .last()
                        .and_then(|snapshot| match &snapshot.phase {
                            ResidentMapSchedulePhase::Sort(sort) => Some((
                                matches!(sort.phase, ResidentMapHeapSortPhase::Extract),
                                sort.next_parent,
                                sort.end,
                                sort.sift
                                    .map(|sift| (sift.root, sift.end, sift.selected_child)),
                                sort.compare.is_some(),
                            )),
                            _ => None,
                        })
                        .expect("ExactKey comparison retains its heap-sort continuation");
                    let pair_tasks = workspace.semantic.pair_tasks.clone();
                    let scalar_cursor = workspace.semantic.scalar_cursor;
                    owner
                        .compact_stopped_roots(lease, RegionSetCollectionKind::Full, roots)
                        .unwrap();
                    owner
                        .refresh_lexical_map_update_candidate_semantics_after_collection(
                            lease,
                            capability,
                            generation,
                            workspace,
                            roots,
                            &[],
                        )
                        .unwrap();
                    assert_eq!(workspace.semantic.pair_tasks, pair_tasks);
                    assert_eq!(workspace.semantic.scalar_cursor, scalar_cursor);
                    let refreshed_sort_progress = workspace
                        .direct_snapshots_for_test()
                        .last()
                        .and_then(|snapshot| match &snapshot.phase {
                            ResidentMapSchedulePhase::Sort(sort) => Some((
                                matches!(sort.phase, ResidentMapHeapSortPhase::Extract),
                                sort.next_parent,
                                sort.end,
                                sort.sift
                                    .map(|sift| (sift.root, sift.end, sift.selected_child)),
                                sort.compare.is_some(),
                            )),
                            _ => None,
                        })
                        .expect("collection refresh preserves the heap-sort continuation");
                    assert_eq!(refreshed_sort_progress, sort_progress);
                    *collected_pending_need = true;
                }
            }
            PreparedResidentMapSnapshotProgress::Pending { work_charged: 1 } => {}
            PreparedResidentMapSnapshotProgress::NeedPairCapacity { work_charged, .. }
                if workspace.direct_snapshots_for_test().next().is_some() =>
            {
                assert!(work_charged <= 64);
                workspace.try_reserve_pending_pair_capacity().unwrap()
            }
            PreparedResidentMapSnapshotProgress::NeedPairCapacity {
                work_charged: 0, ..
            } => workspace.try_reserve_pending_pair_capacity().unwrap(),
            PreparedResidentMapSnapshotProgress::NeedResidentIdentityCapacity { work_charged }
                if workspace.direct_snapshots_for_test().next().is_some() =>
            {
                assert!(work_charged <= 64);
                workspace
                    .try_reserve_pending_resident_identity_capacity()
                    .unwrap()
            }
            PreparedResidentMapSnapshotProgress::NeedResidentIdentityCapacity {
                work_charged: 0,
            } => workspace
                .try_reserve_pending_resident_identity_capacity()
                .unwrap(),
            PreparedResidentMapSnapshotProgress::NeedScheduleCapacity { work_charged }
                if workspace.direct_snapshots_for_test().next().is_some() =>
            {
                assert!(work_charged <= 64);
                workspace
                    .try_reserve_pending_map_schedule_capacity()
                    .unwrap()
            }
            PreparedResidentMapSnapshotProgress::NeedScheduleCapacity { work_charged: 0 } => {
                workspace
                    .try_reserve_pending_map_schedule_capacity()
                    .unwrap()
            }
            PreparedResidentMapSnapshotProgress::NeedResidentSemanticRoot {
                work_charged,
                need,
            } => {
                let direct_hamt_need = matches!(
                    need.locus,
                    PreparedMapUpdateResidentSemanticRootLocus::DirectHamtSnapshotEntry { .. }
                );
                let direct_hamt_representation_need = matches!(
                    need.locus,
                    PreparedMapUpdateResidentSemanticRootLocus::DirectHamtSnapshotEntry {
                        order: PreparedResidentMapSnapshotOrder::Representation,
                        ..
                    }
                );
                if direct_hamt_need {
                    assert!(work_charged <= 64);
                } else {
                    assert_eq!(work_charged, 0);
                }
                if !*collected_pending_need && direct_hamt_representation_need {
                    let pair_tasks = workspace.semantic.pair_tasks.clone();
                    let scalar_cursor = workspace.semantic.scalar_cursor;
                    owner
                        .compact_stopped_roots(lease, RegionSetCollectionKind::Full, roots)
                        .unwrap();
                    owner
                        .refresh_lexical_map_update_candidate_semantics_after_collection(
                            lease,
                            capability,
                            generation,
                            workspace,
                            roots,
                            &[],
                        )
                        .unwrap();
                    assert_eq!(workspace.semantic.pair_tasks, pair_tasks);
                    assert_eq!(workspace.semantic.scalar_cursor, scalar_cursor);
                    assert!(workspace.expects_resident_semantic_root(&need));
                    *collected_pending_need = true;
                }
                let mut child = ExecutionWord::nil();
                owner
                    .fulfill_lexical_map_update_resident_semantic_root(
                        lease,
                        capability,
                        roots[need.source_role()],
                        generation,
                        need.source_role(),
                        &need,
                        &mut child,
                    )
                    .unwrap();
                let child_role = roots.len();
                if !*check_rejected_bind && direct_hamt_need {
                    let mut stale = need.clone();
                    stale.update_generation += 1;
                    assert_eq!(
                        workspace.bind_resident_semantic_root(&stale, child_role),
                        Err(PreparedMapUpdateSemanticPlanRejection::Candidate)
                    );
                    assert!(workspace.expects_resident_semantic_root(&need));
                    *check_rejected_bind = true;
                }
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
            ready @ (PreparedResidentMapSnapshotProgress::Ready { .. }
            | PreparedResidentMapSnapshotProgress::End { .. }) => return ready,
            progress => panic!("resident snapshot returned {progress:?}"),
        }
    }
    panic!("resident snapshot did not remain bounded")
}

fn finish_fragment_detach_session_for_test(
    owner: &RegionSetOwner,
    lease: &SchedulerTermLease,
    session: &mut RegionSetFragmentDetachSession,
) {
    for _ in 0..16_384 {
        match owner
            .advance_fragment_root_batch_detach(lease, session)
            .result
        {
            Ok(RegionSetFragmentDetachProgress::Pending) => {}
            Ok(RegionSetFragmentDetachProgress::Ready) => return,
            Err(rejection) => panic!("direct detach failed: {rejection:?}"),
        }
    }
    panic!("detach session did not remain bounded");
}

#[test]
fn resident_semantic_pair_rebinds_distinct_children_without_module_activation() {
    run_yielding_semantic_pair_rebinds_distinct_children_after_collection(true);
}

fn run_yielding_semantic_pair_rebinds_distinct_children_after_collection(resident_only: bool) {
    const GENERATION: u64 = 73;
    const WORK_BUDGET: usize = 1;

    let domain = Domain::new();
    let qualification = (!resident_only).then(|| {
        domain
            .lease
            .activate_module_literal_image(
                &[ModuleLiteralInput::etf(&EtfTerm::Nil)],
                module_literal_activation_identity(),
                |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
            )
            .unwrap()
    });
    let capability = qualification
        .as_ref()
        .map(crate::ActivatedModuleLiteralCohort::lexical_semantic_capability);

    let mut young = FreshDirectInput::empty();
    let _unrooted_start = append_direct_object(
        &mut young,
        [
            ObjectStorageWord::header(ObjectKind::Tuple, 2).unwrap(),
            ObjectStorageWord::execution(ExecutionWord::small(90).unwrap()),
            ObjectStorageWord::execution(ExecutionWord::small(91).unwrap()),
        ],
    );
    let left_leaf_start = append_direct_object(
        &mut young,
        [
            ObjectStorageWord::header(ObjectKind::Tuple, 2).unwrap(),
            ObjectStorageWord::execution(ExecutionWord::small(1).unwrap()),
            ObjectStorageWord::execution(ExecutionWord::small(2).unwrap()),
        ],
    );
    let right_leaf_start = append_direct_object(
        &mut young,
        [
            ObjectStorageWord::header(ObjectKind::Tuple, 2).unwrap(),
            ObjectStorageWord::execution(ExecutionWord::small(1).unwrap()),
            ObjectStorageWord::execution(ExecutionWord::small(2).unwrap()),
        ],
    );
    let left_child_start = append_direct_object(
        &mut young,
        [
            ObjectStorageWord::header(ObjectKind::Tuple, 2).unwrap(),
            ObjectStorageWord::execution(ExecutionWord::nil()),
            ObjectStorageWord::execution(ExecutionWord::small(8).unwrap()),
        ],
    );
    let right_child_start = append_direct_object(
        &mut young,
        [
            ObjectStorageWord::header(ObjectKind::Tuple, 2).unwrap(),
            ObjectStorageWord::execution(ExecutionWord::nil()),
            ObjectStorageWord::execution(ExecutionWord::small(8).unwrap()),
        ],
    );
    let left_parent_start = append_direct_object(
        &mut young,
        [
            ObjectStorageWord::header(ObjectKind::Tuple, 2).unwrap(),
            ObjectStorageWord::execution(ExecutionWord::nil()),
            ObjectStorageWord::execution(ExecutionWord::small(7).unwrap()),
        ],
    );
    let right_parent_start = append_direct_object(
        &mut young,
        [
            ObjectStorageWord::header(ObjectKind::Tuple, 2).unwrap(),
            ObjectStorageWord::execution(ExecutionWord::nil()),
            ObjectStorageWord::execution(ExecutionWord::small(7).unwrap()),
        ],
    );
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young,
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            descriptor_capacity: 0,
        },
    )
    .unwrap();
    let left_leaf = owner
        .direct_execution_word_for_test(DirectSpace::Young, left_leaf_start, DirectKind::Boxed)
        .unwrap();
    let right_leaf = owner
        .direct_execution_word_for_test(DirectSpace::Young, right_leaf_start, DirectKind::Boxed)
        .unwrap();
    assert_ne!(left_leaf.raw(), right_leaf.raw());
    let left_child = owner
        .direct_execution_word_for_test(DirectSpace::Young, left_child_start, DirectKind::Boxed)
        .unwrap();
    let right_child = owner
        .direct_execution_word_for_test(DirectSpace::Young, right_child_start, DirectKind::Boxed)
        .unwrap();
    assert_ne!(left_child.raw(), right_child.raw());
    owner
        .overwrite_direct_execution_for_test(DirectSpace::Young, left_child_start + 1, left_leaf)
        .unwrap();
    owner
        .overwrite_direct_execution_for_test(DirectSpace::Young, right_child_start + 1, right_leaf)
        .unwrap();
    owner
        .overwrite_direct_execution_for_test(DirectSpace::Young, left_parent_start + 1, left_child)
        .unwrap();
    owner
        .overwrite_direct_execution_for_test(
            DirectSpace::Young,
            right_parent_start + 1,
            right_child,
        )
        .unwrap();
    let mut seed_roots = [
        owner
            .direct_execution_word_for_test(
                DirectSpace::Young,
                left_parent_start,
                DirectKind::Boxed,
            )
            .unwrap(),
        owner
            .direct_execution_word_for_test(
                DirectSpace::Young,
                right_parent_start,
                DirectKind::Boxed,
            )
            .unwrap(),
    ];
    let mut semantic_roots = Vec::new();
    let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
    let _fault_guard = arm_root_bank_pair_second_child_fault();
    let mut calls = 0_usize;
    let mut pair_failure_seen = false;
    let mut collected_after_pair = false;
    let mut pair_retry_budget = None;

    loop {
        calls += 1;
        assert!(calls <= 512, "yielding pair did not make bounded progress");
        let semantic_roots_before = semantic_roots.clone();
        // First admit the two immediate children one at a time. A larger
        // advance then reaches the paired grandchild frontier. After
        // rollback, the observed receipt is the smallest budget that
        // retries that exact pair frontier.
        let work_budget = if semantic_roots.len() < 2 {
            WORK_BUDGET
        } else if pair_failure_seen && semantic_roots.len() == 2 {
            pair_retry_budget.expect("failed pair receipt supplies its retry budget")
        } else {
            64
        };
        let step = owner
            .with_yielding_semantic_pair_loan(|loan| {
                let Some(capability) = capability.as_ref() else {
                    return loan.advance_resident_with_root_bank(
                        &domain.lease,
                        GENERATION,
                        &mut workspace,
                        seed_roots,
                        &mut semantic_roots,
                        PreparedLexicalSemanticPurpose::ExactEquality,
                        work_budget,
                        |_| true,
                    );
                };
                loan.advance_lexical_with_resident_root_bank(
                    &domain.lease,
                    GENERATION,
                    &mut workspace,
                    seed_roots,
                    &mut semantic_roots,
                    capability,
                    PreparedLexicalSemanticPurpose::ExactEquality,
                    PreparedLexicalSemanticOperandRef::Resident(seed_roots[0]),
                    Some(0),
                    None,
                    PreparedLexicalSemanticOperandRef::Resident(seed_roots[1]),
                    Some(1),
                    None,
                    work_budget,
                    |_| true,
                )
            })
            .unwrap();
        let faulted_second_child = take_root_bank_pair_second_child_fault_triggered();
        if faulted_second_child {
            assert!(!pair_failure_seen);
            pair_failure_seen = true;
            assert_eq!(semantic_roots, semantic_roots_before);
            let failed_work = match step.progress {
                PreparedMapUpdateCandidateSemanticProgress::Pending { work_charged } => {
                    work_charged
                }
                other => panic!("failed second child must return Pending: {other:?}"),
            };
            assert!(failed_work <= work_budget);
            assert_eq!(
                step.work,
                failed_work.max(1) + 1,
                "charge the paired need and failed second child"
            );
            pair_retry_budget = Some(step.work);

            continue;
        }

        if pair_failure_seen
            && !collected_after_pair
            && semantic_roots_before.len() == 2
            && semantic_roots.len() == 4
        {
            assert!(matches!(
                step.progress,
                PreparedMapUpdateCandidateSemanticProgress::Pending { work_charged }
                    if work_charged == step.work
            ));
            assert_eq!(Some(step.work), pair_retry_budget);
            assert_eq!(step.work, work_budget);

            let mut inventory = Vec::with_capacity(2 + semantic_roots.len());
            inventory.extend(seed_roots);
            inventory.extend(semantic_roots.iter().copied());
            let before_collection = inventory.clone();
            owner
                .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Full, &mut inventory)
                .unwrap();
            assert_ne!(
                inventory, before_collection,
                "full collection must relocate the inventoried object graph"
            );
            owner
                .refresh_map_update_candidate_semantics_after_collection(
                    &domain.lease,
                    GENERATION,
                    &mut workspace,
                    &inventory,
                    &[],
                )
                .unwrap();
            seed_roots.copy_from_slice(&inventory[..2]);
            semantic_roots.clear();
            semantic_roots.extend_from_slice(&inventory[2..]);
            collected_after_pair = true;
            pair_retry_budget = None;
            continue;
        }

        match step.progress {
            PreparedMapUpdateCandidateSemanticProgress::Pending { work_charged } => {
                assert!(work_charged <= work_budget);
                assert!(step.work >= work_charged.max(1));
                assert!(step.work <= work_budget);
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedPairCapacity {
                work_charged, ..
            } => {
                assert!(work_charged <= work_budget);
                workspace.try_reserve_pending_pair_capacity().unwrap();
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedResidentIdentityCapacity {
                work_charged,
            } => {
                assert!(work_charged <= work_budget);
                workspace
                    .try_reserve_pending_resident_identity_capacity()
                    .unwrap();
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedMapScheduleCapacity {
                work_charged,
            } => {
                assert!(work_charged <= work_budget);
                workspace
                    .try_reserve_pending_map_schedule_capacity()
                    .unwrap();
            }
            PreparedMapUpdateCandidateSemanticProgress::Ready {
                work_charged,
                equal,
            } => {
                assert!(work_charged <= work_budget);
                assert!(pair_failure_seen);
                assert!(collected_after_pair);
                assert!(equal);
                break;
            }
            other => panic!("root bank must fulfill child needs internally: {other:?}"),
        }
    }

    assert!(pair_failure_seen, "the second pair projection was injected");
    workspace.clear();
    owner.close();
}

fn expected_portable_hash<'event>(
    algorithm: PortableHashAlgorithm,
    events: impl IntoIterator<Item = PortableHashEvent<'event>>,
) -> u32 {
    let events = events.into_iter().collect::<Vec<_>>();
    let mut stream = PortableHashStream::new(algorithm);
    stream.try_reserve_events(events.len()).unwrap();
    for event in events {
        stream.accept(event).unwrap();
    }
    stream.finish().unwrap()
}

fn finish_resident_portable_hash_for_test(
    owner: &RegionSetOwner,
    lease: &SchedulerTermLease,
    session: &mut RegionSetPortableHashSession,
) -> u32 {
    for _ in 0..32_768 {
        match owner
            .advance_portable_hash_session(lease, session, 1)
            .unwrap()
        {
            RegionSetPortableHashProgress::Pending { work_charged } => {
                assert_eq!(work_charged, 1);
            }
            RegionSetPortableHashProgress::NeedCapacity { work_charged, need } => {
                assert_eq!(work_charged, 0);
                session.try_reserve_capacity(need).unwrap();
            }
            RegionSetPortableHashProgress::NeedResidentSemanticRoot {
                work_charged,
                frame: _,
                need: _,
                placeholder_prepared: false,
            } => {
                assert_eq!(work_charged, 0);
            }
            RegionSetPortableHashProgress::NeedResidentSemanticRoot {
                work_charged,
                frame,
                need,
                placeholder_prepared: true,
            } => {
                assert_eq!(work_charged, 0);
                let repeated = owner
                    .advance_portable_hash_session(lease, session, 1)
                    .unwrap();
                assert!(matches!(
                    repeated,
                    RegionSetPortableHashProgress::NeedResidentSemanticRoot {
                        work_charged: 0,
                        frame: repeated_frame,
                        need: ref repeated_need,
                        placeholder_prepared: true,
                    } if repeated_frame == frame && repeated_need.matches(&need)
                ));
                owner
                    .fulfill_portable_hash_resident_semantic_root(lease, session, frame, &need)
                    .unwrap();
            }
            RegionSetPortableHashProgress::Ready { work_charged, hash } => {
                assert!(work_charged <= 1);
                return hash;
            }
        }
    }
    panic!("resident portable hash did not remain bounded");
}

fn collect_resident_portable_hash_for_test(
    owner: &mut RegionSetOwner,
    lease: &SchedulerTermLease,
    session: &mut RegionSetPortableHashSession,
) {
    let expected_roots = session.root_count();
    let mut roots = Vec::with_capacity(expected_roots);
    session.visit_roots_mut(|root| roots.push(*root));
    assert_eq!(roots.len(), expected_roots);
    owner
        .compact_stopped_roots(lease, RegionSetCollectionKind::Full, &mut roots)
        .unwrap();
    let mut rewritten = roots.into_iter();
    session.visit_roots_mut(|root| *root = rewritten.next().unwrap());
    assert!(rewritten.next().is_none());
    assert_eq!(
        owner
            .refresh_portable_hash_session_after_collection(lease, session)
            .unwrap(),
        expected_roots
    );
}

/// What a term reads as, as far as a segment can observe it: class, tuple
/// arity and the class of each tuple element, or the rejection it earns.
fn describe_term(term: RegionSetTermRef<'_>) -> String {
    let class = term.class();
    let arity = term.tuple_arity();
    let elements: Vec<String> = match &arity {
        Ok(Some(arity)) => (0..*arity)
            .map(|index| format!("{:?}", term.with_tuple_element(index, |e| e.class())))
            .collect(),
        _ => Vec::new(),
    };
    format!("{class:?}/{arity:?}/{elements:?}")
}

fn describe_with_owner(owner: &RegionSetOwner, word: ExecutionWord) -> String {
    match owner.with_owner_term_ref(word, describe_term) {
        Ok(description) => description,
        Err(rejection) => format!("rejected {rejection:?}"),
    }
}

fn describe_with_segment(segment: &RegionSetSegment<'_>, word: ExecutionWord) -> String {
    match segment.with_term_ref(word, describe_term) {
        Ok(description) => description,
        Err(rejection) => format!("rejected {rejection:?}"),
    }
}

#[derive(Clone, Debug)]
enum SegmentStep {
    Install(Vec<i64>),
    Collect(bool),
    /// Append a cons of two operands, each a live root or a small.
    Cons(usize, usize),
    /// Append a tuple of operands, each a live root or a small.
    Tuple(Vec<usize>),
    Read,
}

fn segment_step() -> impl Strategy<Value = SegmentStep> {
    prop_oneof![
        3 => proptest::collection::vec(-8i64..8, 0..5).prop_map(SegmentStep::Install),
        2 => any::<bool>().prop_map(SegmentStep::Collect),
        3 => (0usize..8, 0usize..8).prop_map(|(head, tail)| SegmentStep::Cons(head, tail)),
        2 => proptest::collection::vec(0usize..8, 0..4).prop_map(SegmentStep::Tuple),
        3 => Just(SegmentStep::Read),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    /// Reads through a segment agree with reads that qualify the owner afresh,
    /// for every live root and every word a movement left stale, across
    /// installs, collections and appends made through the segment.
    #[test]
    fn a_segment_reads_what_a_fresh_open_reads(
        steps in proptest::collection::vec(segment_step(), 1..14)
    ) {
        let domain = Domain::new();
        let hamt = HamtFragmentDomain::new(&domain.vm);
        let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let mut state = RegionSetSegmentState::default();
        let mut segment = owner.open_segment(&mut state);
        let mut roots: Vec<ExecutionWord> = Vec::new();
        let mut stale: Vec<ExecutionWord> = Vec::new();
        for step in steps {
            match step {
                SegmentStep::Install(values) => {
                    let (fragment, _) = hamt.sealed_tuple(&values);
                    let commit = segment
                        .owner_mut()
                        .install_fragment_root_batch(
                            &domain.lease,
                            roots.clone().into_boxed_slice(),
                            fragment,
                            1,
                            RegionSetFragmentInstallVHeapBase::default(),
                        )
                        .unwrap();
                    stale.extend(roots.iter().copied());
                    roots = commit.rewritten_existing_roots.into_vec();
                    roots.extend(commit.exported_roots.iter().copied());
                }
                SegmentStep::Collect(full) => {
                    let kind = if full {
                        RegionSetCollectionKind::Full
                    } else {
                        RegionSetCollectionKind::Minor
                    };
                    stale.extend(roots.iter().copied());
                    segment
                        .owner_mut()
                        .compact_stopped_roots(&domain.lease, kind, &mut roots)
                        .unwrap();
                }
                SegmentStep::Cons(head, tail) => {
                    let operand = |pick: usize| match roots.get(pick % (roots.len() + 1)) {
                        Some(word) => *word,
                        None => segment.owner().small_word(pick as i64).unwrap(),
                    };
                    let (head, tail) = (operand(head), operand(tail));
                    if let Some(word) = build_young(&mut segment, |c| c.alloc_cons(head, tail)).unwrap() {
                        roots.push(word);
                    }
                }
                SegmentStep::Tuple(picks) => {
                    let fields: Vec<ExecutionWord> = picks
                        .iter()
                        .map(|pick| match roots.get(pick % (roots.len() + 1)) {
                            Some(word) => *word,
                            None => segment.owner().small_word(*pick as i64).unwrap(),
                        })
                        .collect();
                    if let Some(word) = build_young(&mut segment, |c| c.alloc_tuple_from_slice(&fields)).unwrap() {
                        roots.push(word);
                    }
                }
                SegmentStep::Read => {}
            }
            for word in roots.iter().chain(stale.iter()).copied() {
                prop_assert_eq!(
                    segment.owner_lexical_class(word),
                    segment.owner().with_owner_term_ref(word, |term| term.class()),
                    "class qualification after movement or mutation for {:?}", word
                );
                let fresh = describe_with_owner(segment.owner(), word);
                prop_assert_eq!(
                    describe_with_segment(&segment, word),
                    fresh,
                    "word {:?} after {} roots, {} stale",
                    word,
                    roots.len(),
                    stale.len()
                );
            }
            let loan = segment.with_term_read_loan(|loan| {
                roots
                    .iter()
                    .map(|word| loan.with_term_ref(*word, describe_term).map_err(|_| ()))
                    .collect::<Vec<_>>()
            });
            let fresh: Vec<_> = roots
                .iter()
                .map(|word| segment.owner().with_owner_term_ref(*word, describe_term).map_err(|_| ()))
                .collect();
            prop_assert_eq!(loan, fresh);
        }
    }
}

/// The segment kernel under Miri: open, read, install and collect through the
/// mutation guard, then read both live and stale words. A word a collection
/// moved must be rejected or read as the fresh open reads it, never followed
/// through the geometry the move invalidated.
#[test]
fn b5_miri_segment_opens_reads_requalifies_and_rejects_a_stale_word() {
    let domain = Domain::new();
    let hamt = HamtFragmentDomain::new(&domain.vm);
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let mut state = RegionSetSegmentState::default();
    let mut segment = owner.open_segment(&mut state);

    let (fragment, _) = hamt.sealed_tuple(&[1, 2, 3]);
    let commit = segment
        .owner_mut()
        .install_fragment_root_batch(
            &domain.lease,
            Box::new([]),
            fragment,
            1,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let mut roots = commit.exported_roots.into_vec();
    let before = roots[0];
    let described = describe_with_segment(&segment, before);
    assert_eq!(described, describe_with_owner(segment.owner(), before));
    assert!(described.contains("Tuple"), "{described}");

    for kind in [
        RegionSetCollectionKind::Minor,
        RegionSetCollectionKind::Full,
    ] {
        segment
            .owner_mut()
            .compact_stopped_roots(&domain.lease, kind, &mut roots)
            .unwrap();
        let live = describe_with_segment(&segment, roots[0]);
        assert_eq!(live, describe_with_owner(segment.owner(), roots[0]));
        assert_eq!(live, described);
        // The pre-collection word is whatever a fresh open says it is.
        assert_eq!(
            describe_with_segment(&segment, before),
            describe_with_owner(segment.owner(), before)
        );
    }

    {
        let nested = segment.reborrow();
        assert_eq!(
            describe_with_segment(&nested, roots[0]),
            describe_with_owner(nested.owner(), roots[0])
        );
    }
    assert_eq!(
        describe_with_segment(&segment, roots[0]),
        describe_with_owner(segment.owner(), roots[0])
    );
}

/// A panic in a read callback, or while a mutation guard is held, leaves the
/// segment readable: the guard discards its geometry as it unwinds, and the
/// next read qualifies the owner again.
#[test]
fn a_panic_under_a_segment_guard_leaves_the_segment_readable() {
    let domain = Domain::new();
    let hamt = HamtFragmentDomain::new(&domain.vm);
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let mut state = RegionSetSegmentState::default();
    let mut segment = owner.open_segment(&mut state);
    let (fragment, _) = hamt.sealed_tuple(&[4, 5]);
    let roots = segment
        .owner_mut()
        .install_fragment_root_batch(
            &domain.lease,
            Box::new([]),
            fragment,
            1,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap()
        .exported_roots;
    let root = roots[0];
    let expected = describe_with_owner(segment.owner(), root);

    let in_read = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = segment.with_term_ref(root, |_| panic!("callback panic"));
    }));
    assert!(in_read.is_err());
    assert_eq!(describe_with_segment(&segment, root), expected);

    let in_guard = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _guard = segment.owner_mut();
        panic!("panic while the owner is exclusively held");
    }));
    assert!(in_guard.is_err());
    assert_eq!(describe_with_segment(&segment, root), expected);
}

#[test]
fn persistent_internal_pid_port_keep_their_literal_area_coordinates() {
    let domain = Domain::new();
    let expected_pid = domain.vm.mint_pid(71, 0).unwrap();
    let expected_port = domain.vm.mint_port(73).unwrap();
    let prepared = PreparedTermBuildPlan::build(0, |builder, _| {
        let pid = builder.pid(expected_pid.clone())?;
        let port = builder.port(expected_port.clone())?;
        let tuple = builder.tuple(&[pid, port])?;
        builder.select_result(tuple)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let mut seed = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let built = seed
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            prepared,
        )
        .unwrap();
    let value = seed
        .detach_fragment_root_batch_for_test(&domain.lease, &[built.exported_root])
        .result
        .unwrap()
        .fragment
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    drop(seed);
    let version = publish_persistent_term_mutation(
        crate::ResidentPersistentTermStoreVersion::new(domain.owner.fragment_publication_domain())
            .put(OwnedTerm::portable_small(1).unwrap(), value)
            .unwrap(),
    );
    let value = version
        .lookup(OwnedTerm::portable_small(1).unwrap())
        .unwrap()
        .unwrap();
    let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
        vec![value],
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
    )
    .unwrap();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let mut imported = owner
        .install_prepared_same_vm_owned_term_import_batch(
            &domain.lease,
            Box::new([]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let tuple = imported.exported_roots[0];
    // The process root has been published. Its area binding now owns the
    // source, so the transient admission claim can retire.
    drop(std::mem::take(&mut imported.literal_area_admissions));
    let source = LiveB5Source::open(&owner).unwrap();
    let DecodedExecutionWord::External(reference) = tuple.decode().unwrap() else {
        panic!("the persistent value remains at its literal-area coordinate")
    };
    let (_, area) = source
        .literal_area_binding(reference, RelocationWordLocation::Root(0))
        .unwrap();
    let tuple_coordinate = area
        .resolve_external_root(reference)
        .expect("the root names one exact public object in the original area");
    assert!(area.contains_public_root(tuple_coordinate));
    assert_eq!(
        source
            .record_kinds()
            .filter(|kind| *kind == DescriptorRecordKind::ResidentLiteralArea)
            .count(),
        1
    );
    let root_words = owner
        .with_owner_term_ref(tuple, |tuple| {
            tuple
                .with_tuple_element(0, |pid| {
                    assert_eq!(
                        pid.with_pid(|value| value == &expected_pid).unwrap(),
                        Some(true)
                    );
                })
                .unwrap()
                .unwrap();
            tuple
                .with_tuple_element(1, |port| {
                    assert_eq!(port.as_port().unwrap().as_ref(), Some(&expected_port));
                })
                .unwrap()
                .unwrap();
            [
                tuple.tuple_element_word(0).unwrap().unwrap(),
                tuple.tuple_element_word(1).unwrap().unwrap(),
            ]
        })
        .unwrap();
    let mut roots = Vec::from(root_words);
    for child in roots.iter().copied() {
        let DecodedExecutionWord::External(child_reference) = child.decode().unwrap() else {
            panic!("the persistent identity remains in its source area")
        };
        assert_eq!(child_reference.owner_slot(), reference.owner_slot());
        assert_ne!(child_reference.word_offset(), reference.word_offset());
        let (_, child_area) = source
            .literal_area_binding(child_reference, RelocationWordLocation::Root(0))
            .unwrap();
        assert!(area.same_source(child_area));
        let child_coordinate = child_area
            .resolve_external_root(child_reference)
            .expect("the child retains its exact original area offset");
        assert!(child_area.contains_public_root(child_coordinate));
    }
    let (_, release) = version
        .erase(OwnedTerm::portable_small(1).unwrap())
        .unwrap()
        .into_parts();
    let release = release.unwrap();
    release.retire();
    // The borrowed children keep their actual source area rooted after the
    // persistent-table owner retires.
    assert_eq!(
        owner.contains_retired_persistent_literal_references(&domain.lease, &roots, &release),
        Ok(true),
    );
    owner
        .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Full, &mut roots)
        .unwrap();
    assert!(
        owner
            .contains_retired_persistent_literal_references(&domain.lease, &roots, &release)
            .unwrap()
    );
    owner
        .with_owner_term_ref(roots[0], |root| {
            assert_eq!(
                root.with_pid(|value| value == &expected_pid).unwrap(),
                Some(true)
            )
        })
        .unwrap();
    owner
        .with_owner_term_ref(roots[1], |root| {
            assert_eq!(root.as_port().unwrap(), Some(expected_port))
        })
        .unwrap();
    roots.clear();
    owner
        .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Full, &mut roots)
        .unwrap();
    assert!(
        !owner
            .contains_retired_persistent_literal_references(&domain.lease, &roots, &release)
            .unwrap()
    );
}

#[test]
fn unread_literal_edges_append_without_recopying_message_shells() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let (value, probe) = fragments.tuple_root(&[7]);
    let version = publish_persistent_term_mutation(
        crate::ResidentPersistentTermStoreVersion::new(domain.owner.fragment_publication_domain())
            .put(
                OwnedTerm::portable_small(1).unwrap(),
                value.into_persistent_term_owned().unwrap(),
            )
            .unwrap(),
    );
    let value = version
        .lookup(OwnedTerm::portable_small(1).unwrap())
        .unwrap()
        .unwrap();
    let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
        vec![value],
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
    )
    .unwrap();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let mut imported = owner
        .install_prepared_same_vm_owned_term_import_batch(
            &domain.lease,
            Box::new([]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let value = imported.exported_roots[0];
    drop(std::mem::take(&mut imported.literal_area_admissions));
    let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
        let value = builder.existing(roots.get(0).unwrap())?;
        let message = builder.tuple(&[value, value])?;
        builder.select_result(message)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([0])).unwrap(),
    )
    .unwrap()
    .with_incoming_message_allocation(Some(RegionSetIncomingMessageAllocation::new(0)));
    let built = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([value]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap();
    let value = built
        .rewritten_existing_roots
        .as_ref()
        .map_or(value, |roots| roots[0]);
    let mut roots = [built.exported_root, value, value];
    let fragment_words = built.fragment_words;
    let fragment_span = built
        .fragment_span
        .expect("the incoming tuple has one attached Fragment receipt");
    let original_ranges = fragment_span.direct_ranges().collect::<Vec<_>>();
    let before = owner.young_word_len();
    let owner_before = owner_projection_state(&owner);
    let fragment_before = owner.heap_word_observation().young_fragment_words;
    assert_heap_stock_matches_census(&owner);
    let (_, release) = version
        .erase(OwnedTerm::portable_small(1).unwrap())
        .unwrap()
        .into_parts();
    let release = release.unwrap();
    release.retire();
    let messages = [RegionSetLiteralMessageRoots::new(
        RegionSetLiteralMessageLane::Ordinary,
        RegionSetLiteralMessageOrdinal::new(1, 0),
        0,
        Some(2),
        fragment_words,
    )];
    let mut carriers = ClaTestCarriers(vec![ClaTestCarrier {
        span: Some(fragment_span),
        words: fragment_words,
        refuse_copy_preparation: true,
    }]);
    let original_roots = roots;
    let mut vheap = RegionSetFragmentInstallVHeapBase::default();
    let refusal = match owner.copy_retired_literal_area_messages(
        &domain.lease,
        &mut roots,
        &messages,
        &mut carriers,
        || panic!("the original message already owns its fragment seat"),
        None,
        None,
        &mut vheap,
        release.area().unwrap(),
    ) {
        Ok(_) => panic!("carrier refusal must precede the message commit"),
        Err(refusal) => refusal,
    };
    assert_eq!(
        refusal.failure.rejection,
        RegionSetFragmentInstallRejection::AllocationFailure
    );
    assert_eq!(refusal.message_progress.len(), 1);
    let scanned = refusal.message_progress[0];
    assert!(scanned.scan_committed);
    assert!(!scanned.copy_committed);
    assert_eq!(scanned.literal_semantic_words, 6);
    assert_eq!(owner_projection_state(&owner), owner_before);
    assert_eq!(roots, original_roots);
    assert_eq!(owner.young_word_len(), before);
    assert_eq!(
        owner.heap_word_observation().young_fragment_words,
        fragment_before
    );
    assert_eq!(vheap, RegionSetFragmentInstallVHeapBase::default());
    let carrier = &carriers.0[0];
    assert_eq!(carrier.words, fragment_words);
    assert_eq!(
        carrier
            .span
            .as_ref()
            .unwrap()
            .direct_ranges()
            .collect::<Vec<_>>(),
        original_ranges
    );

    carriers.0[0].refuse_copy_preparation = false;
    let copied = owner
        .copy_retired_literal_area_messages(
            &domain.lease,
            &mut roots,
            &messages,
            &mut carriers,
            || panic!("the original message already owns its fragment seat"),
            Some(scanned),
            None,
            &mut vheap,
            release.area().unwrap(),
        )
        .unwrap();
    assert_eq!(copied.message_progress.len(), 1);
    assert!(copied.message_progress[0].copy_committed);
    assert_eq!(owner.young_word_len(), before + 6);
    assert_eq!(carriers.0[0].words, fragment_words + 6);
    assert_heap_stock_matches_census(&owner);
    assert!(
        owner
            .contains_retired_persistent_literal_references(&domain.lease, &roots, &release)
            .unwrap()
    );
    assert!(
        !owner
            .contains_retired_persistent_literal_references(&domain.lease, &roots[..1], &release)
            .unwrap()
    );
    assert_eq!(
        owner.heap_word_observation().young_fragment_words,
        fragment_before + 6
    );
    let (visible, fragments, binary) = owner
        .heap_word_observation_for_roots(
            &domain.lease,
            &roots,
            Some((RegionSetCollectionRootRange::new(0, 1), true)),
        )
        .unwrap();
    assert_eq!(
        visible.young_fragment_words, 2,
        "the separate live label retains its own copied graph"
    );
    assert_eq!(fragments, fragment_before + 6);
    assert_eq!(binary, [0, 0]);
    let shared = [roots[0], roots[1], roots[2], roots[0]];
    let (visible, _, _) = owner
        .heap_word_observation_for_roots(
            &domain.lease,
            &shared,
            Some((RegionSetCollectionRootRange::new(0, 1), true)),
        )
        .unwrap();
    assert_eq!(
        visible.young_fragment_words,
        fragment_before + 6,
        "an ordinary root retains a graph shared with Inbox"
    );

    let fields = {
        let source = LiveB5Source::open_region_set_detach(&owner).unwrap();
        let DecodedExecutionWord::Direct(reference) = roots[0].decode().unwrap() else {
            panic!()
        };
        let (space, index, _) = source
            .direct_coordinate(reference, RelocationWordLocation::Root(0))
            .unwrap();
        [
            source
                .word(space, index + 1)
                .unwrap()
                .decode_execution()
                .unwrap(),
            source
                .word(space, index + 2)
                .unwrap()
                .decode_execution()
                .unwrap(),
        ]
    };
    assert_ne!(fields[0], fields[1]);
    assert_ne!(fields[0], roots[1]);
    assert_ne!(fields[1], roots[1]);
    let source = LiveB5Source::open_region_set_detach(&owner).unwrap();
    let DecodedExecutionWord::External(reference) = roots[1].decode().unwrap() else {
        panic!("the separate live label keeps its original literal-area coordinate")
    };
    let (_, area) = source
        .literal_area_binding(reference, RelocationWordLocation::Root(0))
        .unwrap();
    assert!(area.same_source(release.area().unwrap()));
    let coordinate = area
        .resolve_external_root(reference)
        .expect("the live label retains its exact original area offset");
    assert!(area.contains_public_root(coordinate));
    let retired_area = release.area().unwrap();
    for root in fields {
        owner
            .with_owner_term_ref(root, |tuple| {
                tuple
                    .with_tuple_element(0, |value| {
                        assert!(matches!(
                            value.as_number().unwrap(),
                            Some(RegionSetNumber::Small(7))
                        ));
                    })
                    .unwrap()
            })
            .unwrap();
    }
    let words_after_copy = owner.young_word_len();
    let owner_after_copy = owner_projection_state(&owner);
    let roots_after_copy = roots;
    let carrier_words_after_copy = carriers.0[0].words;
    let rescanned_message = [RegionSetLiteralMessageRoots::new(
        RegionSetLiteralMessageLane::Ordinary,
        RegionSetLiteralMessageOrdinal::new(1, 0),
        0,
        Some(2),
        carrier_words_after_copy,
    )];
    let rescanned = owner
        .copy_retired_literal_area_messages(
            &domain.lease,
            &mut roots,
            &rescanned_message,
            &mut carriers,
            || panic!("the existing message fragment already has a seat"),
            None,
            None,
            &mut vheap,
            retired_area,
        )
        .unwrap();
    assert_eq!(rescanned.message_progress.len(), 1);
    assert_eq!(rescanned.message_progress[0].literal_semantic_words, 0);
    assert!(rescanned.message_progress[0].copy_committed);
    assert_eq!(owner.young_word_len(), words_after_copy);
    assert_eq!(owner_projection_state(&owner), owner_after_copy);
    assert_eq!(roots, roots_after_copy);
    assert_eq!(carriers.0[0].words, carrier_words_after_copy);
    roots[1] = ExecutionWord::nil();
    assert_eq!(
        owner.contains_retired_persistent_literal_references(&domain.lease, &roots, &release),
        Ok(false)
    );
    assert_eq!(
        owner.retire_unreferenced_literal_area_bindings(&domain.lease, &roots, retired_area),
        Ok(false)
    );
    drop(release);
    drop(version);
    owner.close();
    assert!(probe.upgrade().is_none());
}

#[test]
fn unread_literal_nested_binary_occurrences_copy_headers_and_share_payload() {
    for length in [4, 1024] {
        let domain = Domain::new();
        let mut seed = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let binary = builder.binary(crate::OwnedBinaryBytes::from_vec(vec![7; length]))?;
            let tuple = builder.tuple(&[binary, binary])?;
            builder.select_result(tuple)
        })
        .unwrap()
        .prepare_same_vm_process_term_build(
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
        )
        .unwrap();
        let built = seed
            .install_prepared_term_build(
                &domain.lease,
                Box::new([]),
                RegionSetFragmentInstallVHeapBase::default(),
                plan,
            )
            .unwrap();
        let detached = seed
            .detach_fragment_root_batch_for_test(&domain.lease, &[built.exported_root])
            .result
            .unwrap();
        let fragment = detached.fragment.into_shared().unwrap();
        let value = PersistentRoot::from_fragment_group(fragment.publish_roots().unwrap(), 0)
            .unwrap()
            .into_persistent_term_owned()
            .unwrap();
        drop(fragment);
        drop(seed);
        let version = publish_persistent_term_mutation(
            crate::ResidentPersistentTermStoreVersion::new(
                domain.owner.fragment_publication_domain(),
            )
            .put(OwnedTerm::portable_small(1).unwrap(), value)
            .unwrap(),
        );
        let value = version
            .lookup(OwnedTerm::portable_small(1).unwrap())
            .unwrap()
            .unwrap();
        let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
            vec![value],
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        )
        .unwrap();
        let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let mut imported = owner
            .install_prepared_same_vm_owned_term_import_batch(
                &domain.lease,
                Box::new([]),
                prepared,
                RegionSetFragmentInstallVHeapBase::default(),
            )
            .unwrap();
        let mut roots = [imported.exported_roots[0]; 2];
        let published_area = {
            let source = LiveB5Source::open(&owner).unwrap();
            let DecodedExecutionWord::External(reference) = roots[0].decode().unwrap() else {
                panic!("published binaries retain the original literal-area root")
            };
            let (_, area) = source
                .literal_area_binding(reference, RelocationWordLocation::Root(0))
                .unwrap();
            let coordinate = area
                .resolve_external_root(reference)
                .expect("the imported root resolves to its exact public area coordinate");
            assert!(area.contains_public_root(coordinate));
            area.clone()
        };
        drop(std::mem::take(&mut imported.literal_area_admissions));
        assert_eq!(published_area.outstanding_admissions(), 0);
        let (_, release) = version
            .erase(OwnedTerm::portable_small(1).unwrap())
            .unwrap()
            .into_parts();
        let release = release.unwrap();
        release.retire();
        let before = owner.young_word_len();
        let mut vheap = RegionSetFragmentInstallVHeapBase {
            young_binary_words: 9,
            old_binary_words: 11,
        };
        let messages = [
            RegionSetLiteralMessageRoots::new(
                RegionSetLiteralMessageLane::Ordinary,
                RegionSetLiteralMessageOrdinal::new(1, 0),
                0,
                None,
                0,
            ),
            RegionSetLiteralMessageRoots::new(
                RegionSetLiteralMessageLane::Ordinary,
                RegionSetLiteralMessageOrdinal::new(2, 0),
                1,
                None,
                0,
            ),
        ];
        let mut carriers = ClaTestCarriers(vec![
            ClaTestCarrier {
                span: None,
                words: 0,
                refuse_copy_preparation: false,
            },
            ClaTestCarrier {
                span: None,
                words: 0,
                refuse_copy_preparation: false,
            },
        ]);
        let mut reservations = 0;
        let refusal = match owner.copy_retired_literal_area_messages(
            &domain.lease,
            &mut roots,
            &messages,
            &mut carriers,
            || {
                reservations += 1;
                if reservations == 1 {
                    Ok(())
                } else {
                    Err(RegionSetTermBuildRejection::Allocation)
                }
            },
            None,
            None,
            &mut vheap,
            &published_area,
        ) {
            Ok(_) => panic!("the second message seat must refuse before its copy"),
            Err(refusal) => refusal,
        };
        assert_eq!(
            refusal.failure.rejection,
            RegionSetFragmentInstallRejection::AllocationFailure
        );
        assert_eq!(refusal.message_progress.len(), 2);
        assert!(refusal.message_progress[0].copy_committed);
        assert!(refusal.message_progress[1].scan_committed);
        assert!(!refusal.message_progress[1].copy_committed);
        assert!(carriers.0[0].span.is_some());
        assert!(carriers.0[0].words > 0);
        assert!(carriers.0[1].span.is_none());
        assert_eq!(carriers.0[1].words, 0);
        assert_eq!(
            vheap.young_binary_words,
            9 + if length == 1024 { 256 } else { 0 }
        );
        assert_eq!(vheap.old_binary_words, 11);
        assert_eq!(roots[1], imported.exported_roots[0]);
        let copied = owner
            .copy_retired_literal_area_messages(
                &domain.lease,
                &mut roots,
                &messages[1..],
                &mut carriers,
                || {
                    reservations += 1;
                    Ok(())
                },
                Some(refusal.message_progress[1]),
                None,
                &mut vheap,
                &published_area,
            )
            .unwrap();
        assert_eq!(copied.message_progress.len(), 1);
        assert!(copied.message_progress[0].copy_committed);
        assert_eq!(reservations, 3);
        assert_eq!(
            vheap.young_binary_words,
            9 + if length == 1024 { 512 } else { 0 }
        );
        assert_eq!(vheap.old_binary_words, 11);
        let per_copy = if length == 4 { 9 } else { 19 };
        for off_heap in [false, true] {
            let (visible, fragments, excluded_binary) = owner
                .heap_word_observation_for_roots(
                    &domain.lease,
                    &roots,
                    Some((RegionSetCollectionRootRange::new(0, 2), off_heap)),
                )
                .unwrap();
            assert_eq!(visible.young_words, if off_heap { 0 } else { 2 * per_copy });
            assert_eq!(fragments, 2 * per_copy);
            assert_eq!(excluded_binary, [if length == 1024 { 512 } else { 0 }, 0]);
            let shared = [roots[0], roots[1], roots[0]];
            let (visible, _, excluded_binary) = owner
                .heap_word_observation_for_roots(
                    &domain.lease,
                    &shared,
                    Some((RegionSetCollectionRootRange::new(0, 2), off_heap)),
                )
                .unwrap();
            assert_eq!(
                visible.young_words,
                if off_heap { per_copy } else { 2 * per_copy }
            );
            assert_eq!(excluded_binary, [if length == 1024 { 256 } else { 0 }, 0]);
        }
        let physical_window_words = if length == 4 { 4 } else { 6 };
        assert_eq!(
            owner.young_word_len(),
            before + 2 * (3 + 2 * physical_window_words)
        );
        let source = LiveB5Source::open_region_set_detach(&owner).unwrap();
        let DecodedExecutionWord::Direct(reference) = roots[0].decode().unwrap() else {
            panic!()
        };
        let (space, index, _) = source
            .direct_coordinate(reference, RelocationWordLocation::Root(0))
            .unwrap();
        let mut windows = Vec::new();
        for index in index + 1..index + 3 {
            let word = source
                .word(space, index)
                .unwrap()
                .decode_execution()
                .unwrap();
            let DecodedExecutionWord::Direct(reference) = word.decode().unwrap() else {
                panic!()
            };
            let (space, index, _) = source
                .direct_coordinate(reference, RelocationWordLocation::Root(0))
                .unwrap();
            let Ok(ObjectStorageControl::Header(header)) =
                source.word(space, index).unwrap().decode_control()
            else {
                panic!()
            };
            windows.push((
                word,
                source.validate_binary_window(space, index, header).unwrap(),
            ));
        }
        assert_ne!(windows[0].0, windows[1].0);
        assert_eq!(windows[0].1.bit_len, (length * 8) as u64);
        if length == 1024 {
            let a = windows[0].1.lease.unwrap();
            let b = windows[1].1.lease.unwrap();
            assert_ne!(a.slot_index, b.slot_index);
            assert_eq!(a.root_identity, b.root_identity);
            assert!(!a.borrowed_immutable && !b.borrowed_immutable);
        } else {
            assert!(windows[0].1.lease.is_none() && windows[1].1.lease.is_none());
        }
        drop(windows);
        owner
            .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Full, &mut roots)
            .unwrap();
        for off_heap in [false, true] {
            let (_, fragments, excluded_binary) = owner
                .heap_word_observation_for_roots(
                    &domain.lease,
                    &roots,
                    Some((RegionSetCollectionRootRange::new(0, 2), off_heap)),
                )
                .unwrap();
            assert_eq!(fragments, 0);
            assert_eq!(
                excluded_binary,
                [if off_heap && length == 1024 { 512 } else { 0 }, 0],
                "on-heap resident carriers remain visible after incorporation"
            );
        }
        assert_eq!(
            owner.contains_retired_persistent_literal_references(&domain.lease, &roots, &release),
            Ok(false)
        );
        assert_eq!(
            owner.retire_unreferenced_literal_area_bindings(&domain.lease, &roots, &published_area),
            Ok(false)
        );
        drop(release);
        drop(version);
        owner.close();
    }
}

#[test]
fn unread_literal_grafts_preserve_surrounding_descriptor_containers() {
    for kind in [0, 1, 2, 3, 4] {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let (value, probe) = fragments.tuple_root(&[7]);
        let version = publish_persistent_term_mutation(
            crate::ResidentPersistentTermStoreVersion::new(
                domain.owner.fragment_publication_domain(),
            )
            .put(
                OwnedTerm::portable_small(1).unwrap(),
                value.into_persistent_term_owned().unwrap(),
            )
            .unwrap(),
        );
        let value = version
            .lookup(OwnedTerm::portable_small(1).unwrap())
            .unwrap()
            .unwrap();
        let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
            vec![value],
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        )
        .unwrap();
        let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let mut imported = owner
            .install_prepared_same_vm_owned_term_import_batch(
                &domain.lease,
                Box::new([]),
                prepared,
                RegionSetFragmentInstallVHeapBase::default(),
            )
            .unwrap();
        let value = imported.exported_roots[0];
        // The persistent value is now published in the owner. The owner
        // binding, rather than the import's temporary admission claim, keeps
        // the original source available until the message copy completes.
        drop(std::mem::take(&mut imported.literal_area_admissions));
        let copied_roots = if kind == 1 { 1 } else { 2 };
        let initial_map_pair_count = if kind == 1 { 32 } else { 2 };
        let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
            let value = builder.existing(roots.get(0).unwrap())?;
            let result = if kind == 3 {
                builder.local_fun(
                    Atom::known("unread_module"),
                    domain.vm.mint_pid(0, 0).unwrap(),
                    2,
                    3,
                    -8,
                    91,
                    [7; 16],
                    &[value, value],
                )?
            } else if kind == 2 {
                let module = builder.atom(Atom::known("unread_module"))?;
                let name = builder.atom(Atom::known("unread_record"))?;
                let first = builder.atom(Atom::known("first"))?;
                let second = builder.atom(Atom::known("second"))?;
                builder.native_record(module, name, true, &[(first, value), (second, value)])?
            } else {
                let mut pairs = Vec::new();
                for key in 0..initial_map_pair_count {
                    let key_word = builder.small(key as i64)?;
                    let value_word = if kind == 1 && key != 0 {
                        builder.small(key as i64)?
                    } else {
                        value
                    };
                    pairs.push((key_word, value_word));
                }
                builder.canonical_map(
                    &pairs,
                    CanonicalMapBuildBudget::new(64, 4096, 16384, 1 << 20),
                )?
            };
            builder.select_result(result)
        })
        .unwrap()
        .prepare_same_vm_process_term_build(
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
            TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([0])).unwrap(),
        )
        .unwrap();
        let plan = if kind == 1 || kind == 4 {
            plan
        } else {
            plan.with_incoming_message_allocation(Some(RegionSetIncomingMessageAllocation::new(0)))
        };
        let built = owner
            .install_prepared_term_build(
                &domain.lease,
                Box::new([value]),
                RegionSetFragmentInstallVHeapBase::default(),
                plan,
            )
            .unwrap();
        let mut value = built
            .rewritten_existing_roots
            .as_ref()
            .map_or(value, |roots| roots[0]);
        let mut message = built.exported_root;
        let mut fragment_words = built.fragment_words;
        let mut fragment_span = built.fragment_span;
        if kind == 1 {
            let hash_store = PersistentMapStore::new_dynamic(domain.vm.clone());
            let hashes = (0_i64..32)
                .map(|key| {
                    hash_store
                        .map_update_hash_for_test(&persistent_small(key))
                        .unwrap()
                })
                .collect::<Vec<_>>();
            let incoming_key = ExecutionWord::small(32).unwrap();
            let incoming_value = ExecutionWord::small(32).unwrap();
            let incoming_hash = hash_store
                .map_update_hash_for_test(&persistent_small(32))
                .unwrap();
            let promotion =
                PreparedMapUpdateFlatPromotion::new(hashes, (0_usize..33).collect(), 32).unwrap();
            let receipt = owner
                .prepare_map_update_point_receipt(
                    &domain.lease,
                    1,
                    1,
                    message,
                    2,
                    incoming_key,
                    3,
                    incoming_value,
                    incoming_hash,
                    PreparedMapUpdatePointRoute::FlatPromote {
                        insertion: 32,
                        pair_count: 32,
                    },
                )
                .unwrap();
            let promoted = owner
                .install_prepared_map_update_point_with_flat_promotion(
                    &domain.lease,
                    1,
                    vec![value, message, incoming_key, incoming_value].into_boxed_slice(),
                    receipt,
                    Some(promotion),
                )
                .unwrap_or_else(|failure| {
                    panic!("the 32-pair message map promotes: {:?}", failure.rejection)
                });
            let RegionSetMapUpdatePointCommit::Changed {
                rewritten_existing_roots,
                result_root_ordinal,
                retirement_incident,
                ..
            } = promoted
            else {
                panic!("the missing 33rd key promotes the message map")
            };
            assert_eq!(result_root_ordinal, 1);
            assert!(!retirement_incident);
            message = rewritten_existing_roots[result_root_ordinal];
            let source = LiveB5Source::open(&owner).unwrap();
            let DecodedExecutionWord::Direct(reference) = message.decode().unwrap() else {
                panic!("the promoted message map is a direct HAMT allocation")
            };
            let (space, start, direct_kind) = source
                .direct_coordinate(reference, RelocationWordLocation::Root(0))
                .unwrap();
            assert_eq!(direct_kind, DirectKind::Boxed);
            let view = super::map_allocation::DirectMapAllocationView::at(&source, space, start)
                .unwrap()
                .expect("the promoted message map has a checked direct allocation");
            assert!(matches!(
                view.kind(),
                DirectMapAllocationKind::HamtHead { map_size: 33, .. }
            ));

            // The update above promotes an ordinary resident map. Detach that
            // exact HAMT, close its sender, and install it in a fresh owner as
            // an incoming Message. This gives the scan the actual copied
            // allocation receipt without leaving the promoted source graph in
            // the receiver as garbage.
            let detached = owner
                .detach_fragment_root_batch_for_test(&domain.lease, &[message])
                .result
                .unwrap();
            let owned = detached
                .fragment
                .into_owned_roots()
                .unwrap()
                .into_terms()
                .next()
                .expect("the promoted HAMT has one detached root");
            owner.close();
            owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
            let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
                vec![owned],
                |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            )
            .unwrap()
            .with_incoming_message_allocation(Some(RegionSetIncomingMessageAllocation::new(0)));
            let mut imported = owner
                .install_prepared_same_vm_owned_term_import_batch(
                    &domain.lease,
                    Box::new([]),
                    prepared,
                    RegionSetFragmentInstallVHeapBase::default(),
                )
                .unwrap();
            message = imported.exported_roots[0];
            fragment_span = imported.fragment_span;
            fragment_words = if imported.report.placed_in_fragment {
                imported.report.imported_allocation_words
            } else {
                0
            };
            drop(std::mem::take(&mut imported.literal_area_admissions));
            let key_zero = ExecutionWord::small(0).unwrap();
            let mut retained_value = None;
            owner
                .with_owner_term_ref(message, |map| {
                    map.visit_map_entries(|key, field| {
                        if key.word == key_zero {
                            retained_value = Some(field.word);
                            false
                        } else {
                            true
                        }
                    })
                    .unwrap();
                })
                .unwrap();
            value = retained_value.expect("the copied HAMT retains key zero's literal value");
        }
        let mut roots = [message, value, message];
        if kind == 4 {
            assert_eq!(fragment_words, 0);
            assert!(fragment_span.is_none());
        } else {
            assert!(fragment_words > 0);
            assert!(fragment_span.is_some());
        }
        let (_, release) = version
            .erase(OwnedTerm::portable_small(1).unwrap())
            .unwrap()
            .into_parts();
        let release = release.unwrap();
        release.retire();
        let before = owner.young_word_len();
        let mut carriers = ClaTestCarriers(vec![ClaTestCarrier {
            span: fragment_span,
            words: fragment_words,
            refuse_copy_preparation: false,
        }]);
        let messages = [RegionSetLiteralMessageRoots::new(
            RegionSetLiteralMessageLane::Ordinary,
            RegionSetLiteralMessageOrdinal::new(1, 0),
            0,
            None,
            fragment_words,
        )];
        let mut vheap = RegionSetFragmentInstallVHeapBase::default();
        let copied = owner
            .copy_retired_literal_area_messages(
                &domain.lease,
                &mut roots,
                &messages,
                &mut carriers,
                || panic!("the source message already owns its fragment seat"),
                None,
                None,
                &mut vheap,
                release.area().unwrap(),
            )
            .unwrap();
        assert_eq!(copied.message_progress.len(), 1);
        assert!(copied.message_progress[0].scan_committed);
        assert!(copied.message_progress[0].copy_committed);
        assert_heap_stock_matches_census(&owner);
        if kind == 4 {
            assert_eq!(owner.young_word_len(), before);
            assert!(carriers.0[0].span.is_none());
            assert_eq!(carriers.0[0].words, 0);
            assert!(
                owner
                    .contains_retired_persistent_literal_references(&domain.lease, &[], &release)
                    .unwrap(),
                "allocated ordinary garbage fields still require the resident Major"
            );
            owner.close();
            continue;
        }
        assert_eq!(owner.young_word_len(), before + copied_roots * 2);
        assert_eq!(carriers.0[0].words, fragment_words + copied_roots * 2);
        assert!(carriers.0[0].span.is_some());
        assert_eq!(
            roots[0], roots[2],
            "the original container remains one alias"
        );
        let mut children = Vec::new();
        if kind <= 1 {
            let source = LiveB5Source::open(&owner).unwrap();
            let DecodedExecutionWord::Direct(reference) = roots[0].decode().unwrap() else {
                panic!("a canonical resident map uses its checked direct allocation")
            };
            let (space, start, direct_kind) = source
                .direct_coordinate(reference, RelocationWordLocation::Root(0))
                .unwrap();
            assert_eq!(direct_kind, DirectKind::Boxed);
            let view = super::map_allocation::DirectMapAllocationView::at(&source, space, start)
                .unwrap()
                .expect("the message map has a checked direct allocation");
            if kind == 1 {
                assert!(matches!(
                    view.kind(),
                    DirectMapAllocationKind::HamtHead { map_size: 33, .. }
                ));
            } else {
                assert_eq!(
                    view.kind(),
                    DirectMapAllocationKind::FlatMap { pair_count: 2 },
                    "the small container retains its checked direct FlatMap head"
                );
            }
            owner
                .with_owner_term_ref(roots[0], |map| {
                    assert_eq!(
                        map.visit_map_entries(|_, value| {
                            children.push(value.word);
                            true
                        })
                        .unwrap(),
                        Some(if kind == 1 { 33 } else { 2 })
                    );
                })
                .unwrap();
        } else {
            let source = LiveB5Source::open_region_set_detach(&owner).unwrap();
            let DecodedExecutionWord::External(reference) = roots[0].decode().unwrap() else {
                panic!("the native record and local fun retain owner descriptors")
            };
            let index = (reference.owner_slot() - 1) as usize;
            let (_, plan, _) = source.record_pointer(index).unwrap();
            assert_eq!(
                plan.kind,
                if kind == 2 {
                    DescriptorRecordKind::ResidentNativeRecord
                } else {
                    DescriptorRecordKind::ResidentFun
                }
            );
            RegionSetOwner::visit_unread_descriptor_fields(&source, index, |_, fields| {
                children.extend_from_slice(fields);
                Ok(())
            })
            .unwrap();
        }
        assert!(children.iter().all(|child| *child != roots[1]));
        let mut copied = Vec::new();
        // Native records trace their definition as well as public values.
        let children = if kind == 2 {
            &children[1..]
        } else {
            &children[..]
        };
        for &word in children {
            if matches!(word.decode().unwrap(), DecodedExecutionWord::Direct(_))
                && !copied.contains(&word)
            {
                copied.push(word);
            }
        }
        assert_eq!(copied.len(), copied_roots);
        for word in copied {
            owner
                .with_owner_term_ref(word, |tuple| {
                    tuple
                        .with_tuple_element(0, |value| {
                            assert!(matches!(
                                value.as_number().unwrap(),
                                Some(RegionSetNumber::Small(7))
                            ));
                        })
                        .unwrap()
                })
                .unwrap();
        }
        if kind == 1 {
            owner
                .with_owner_term_ref(roots[0], |map| {
                    let RegionSetBoundedMapProjection::Pairs(mut pairs) =
                        map.bounded_map_pairs(33, 1).unwrap()
                    else {
                        panic!()
                    };
                    pairs.sort_by_key(|(key, _)| match key {
                        crate::LexicalBoundedMapField::Small(key) => *key,
                        _ => panic!(),
                    });
                    let expected = (0..33)
                        .map(|key| {
                            (
                                crate::LexicalBoundedMapField::Small(key),
                                if key == 0 {
                                    crate::LexicalBoundedMapField::SmallTuple(Box::new([7]))
                                } else {
                                    crate::LexicalBoundedMapField::Small(key)
                                },
                            )
                        })
                        .collect::<Vec<_>>();
                    assert_eq!(
                        pairs, expected,
                        "the original HAMT key/hash/token order still returns every value"
                    );
                })
                .unwrap();
        }
        let retired_area = release.area().unwrap();
        let source = LiveB5Source::open_region_set_detach(&owner).unwrap();
        let DecodedExecutionWord::External(reference) = roots[1].decode().unwrap() else {
            panic!("the retained non-message root still names the original literal area")
        };
        let (_, area) = source
            .literal_area_binding(reference, RelocationWordLocation::Root(0))
            .unwrap();
        assert!(area.same_source(retired_area));
        roots[1] = ExecutionWord::nil();
        assert_eq!(
            owner.contains_retired_persistent_literal_references(&domain.lease, &roots, &release),
            Ok(false)
        );
        assert_eq!(
            owner.retire_unreferenced_literal_area_bindings(&domain.lease, &roots, retired_area),
            Ok(false)
        );
        drop(release);
        drop(version);
        owner.close();
        assert!(
            probe.upgrade().is_none(),
            "surrounding Message containers retain no original source roots"
        );
    }
}

fn build_young<R>(
    segment: &mut RegionSetSegment<'_>,
    build: impl FnOnce(&mut YoungCursor<'_>) -> Result<R, YoungAllocError>,
) -> Result<Option<R>, RegionSetTermBuildRejection> {
    let Some(mut cursor) = segment.open_young_cursor()? else {
        return Ok(None);
    };
    let built = match build(&mut cursor) {
        Ok(built) => built,
        Err(YoungAllocError::OutOfSpace { .. }) => return Ok(None),
        Err(YoungAllocError::Rejected(error)) => return Err(error),
    };
    cursor
        .commit()
        .expect("a complete test transaction commits");
    Ok(Some(built))
}

fn append_snapshot_cons_for_test(
    owner: &mut RegionSetOwner,
    roots: &[ExecutionWord],
    accumulator: usize,
    head: ExecutionWord,
    base: RegionSetFragmentInstallVHeapBase,
) -> Option<RegionSetTermBuildCommit> {
    let tail = *roots.get(accumulator)?;
    let mut state = RegionSetSegmentState::default();
    let mut segment = owner.open_segment(&mut state);
    let word = build_young(&mut segment, |cursor| cursor.alloc_cons(head, tail)).ok()??;
    Some(RegionSetTermBuildCommit {
        cohort_outputs: None,
        rewritten_existing_roots: None,
        exported_root: word,
        constructed_objects: 1,
        constructed_words: 2,
        allocation_words: 2,
        fragment_words: 0,
        fragment_span: None,
        replacement_young_binary_words: base.young_binary_words,
        replacement_old_binary_words: base.old_binary_words,
        retirement_incident: false,
    })
}
