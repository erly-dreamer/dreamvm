#[test]
fn selected_owned_magnitude_retry_retains_the_same_limb_allocation() {
    let mut session = SelectedTermBuildSession::new();
    let mut source = Vec::new();
    source.try_reserve_exact(2).unwrap();
    source.extend_from_slice(&[u64::MAX, 1]);
    let pointer = source.as_ptr();
    arm_exact_box_overcapacity_fault();
    let (source, refusal) = session
        .apply_owned_integer_magnitude(false, source)
        .unwrap_err();
    assert_eq!(refusal, RegionSetTermBuildRejection::Allocation);
    assert_eq!(source.as_ptr(), pointer);
    assert!(session.stack.is_empty());
    assert!(session.builder.nodes.is_empty());
    assert!(session.builder.values.is_empty());
    session
        .apply_owned_integer_magnitude(false, source)
        .unwrap();
    let TermBuildNode::BigInt { limbs, sign } = &session.builder.nodes[0] else {
        panic!("canonical magnitude lost its existing bigint representation");
    };
    assert_eq!(limbs.as_ptr(), pointer);
    assert_eq!(&**limbs, &[u64::MAX, 1]);
    assert_eq!(*sign, ResidentBigIntSign::Positive);
    assert_eq!(session.stack.len(), 1);
}

#[test]
fn selected_owned_magnitude_normalizes_small_and_rejects_trailing_zero() {
    let mut session = SelectedTermBuildSession::new();
    session
        .apply_owned_integer_magnitude(true, vec![5])
        .unwrap();
    assert!(matches!(
        session.builder.values[0],
        TermBuildValue::Small(-5)
    ));
    let (source, failure) = session
        .apply_owned_integer_magnitude(false, vec![1, 0])
        .unwrap_err();
    assert_eq!(source, [1, 0]);
    assert_eq!(failure, RegionSetTermBuildRejection::Capacity);
    assert_eq!(session.stack.len(), 1);
    assert_eq!(session.builder.values.len(), 1);
}

mod b5_families;
mod b5_lifecycle;
mod detach;
mod fragment_heap_copy;
mod map_update;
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
    fragment_heap_copy_normalizes_large_structural_maps_to_one_canonical_descriptor,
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
use crate::atom_registry;
use crate::external_manifest::{ExternalManifestDomain, ExternalManifestVmOwner};
use crate::otp_hamt::{InsertPolicy, KeySemantics, MapKeyHash64, ValueIdentity};
use crate::{
    ExternalNodeLease, FragmentStorageWord, ModuleLiteralInput, NodeIdentityReservation, OwnedTerm,
    OwnedTermCohort, OwnedTermVisitEvent, OwnedTermVisitFailure, OwnedTermVisitor, Pid, Port,
    VmIdentityDomain, VmIdentityRuntimeOwner,
};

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

#[test]
fn lexical_class_preserves_tuple_validation_and_expired_domain_refusal() {
    fn old_exact_probe(
        term: RegionSetTermRef<'_>,
    ) -> Result<RegionSetExactProbe, RegionSetTermProjectionRejection> {
        if let Some(value) = term.as_small() {
            return Ok(RegionSetExactProbe::Immediate(
                RegionSetExactImmediate::Small(value),
            ));
        }
        if term.is_nil() {
            return Ok(RegionSetExactProbe::Immediate(RegionSetExactImmediate::Nil));
        }
        if let Some(atom) = term.as_atom()? {
            return Ok(RegionSetExactProbe::Immediate(
                RegionSetExactImmediate::Atom(atom),
            ));
        }
        term.class().map(RegionSetExactProbe::OtherClass)
    }

    let domain = Domain::new();
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput {
                words: vec![
                    ObjectStorageWord::header(ObjectKind::Tuple, 1).unwrap(),
                    ObjectStorageWord::execution(nil_word()),
                ]
                .into_boxed_slice(),
                starts: vec![DirectStartShape::Boxed, DirectStartShape::Interior]
                    .into_boxed_slice(),
                capacity: 2,
            },
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 0,
        },
    )
    .unwrap();
    let root = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    assert_eq!(
        owner.owner_lexical_class(root),
        owner.with_owner_term_ref(root, |term| term.class())
    );
    assert_eq!(
        owner
            .with_owner_term_ref(root, |term| term.class())
            .unwrap()
            .unwrap(),
        LexicalTermClass::Tuple { arity: 1 }
    );
    assert_eq!(
        owner.owner_lexical_small(root),
        owner.with_owner_term_ref(root, |term| term.as_small())
    );
    assert_eq!(
        owner.owner_lexical_exact_probe(root),
        owner.with_owner_term_ref(root, old_exact_probe)
    );

    let small = ExecutionWord::small(27).unwrap();
    let nil = ExecutionWord::nil();
    for word in [small, nil] {
        assert_eq!(
            owner.owner_lexical_class(word),
            owner.with_owner_term_ref(word, |term| term.class())
        );
        assert_eq!(
            owner.owner_lexical_small(word),
            owner.with_owner_term_ref(word, |term| term.as_small())
        );
        assert_eq!(
            owner.owner_lexical_exact_probe(word),
            owner.with_owner_term_ref(word, old_exact_probe)
        );
    }

    let atom = crate::atom_registry::intern("lexical_class_scalar_probe_atom");
    let atom_word = ExecutionWord::atom(atom.index()).unwrap();
    assert_eq!(
        owner.owner_lexical_class(atom_word),
        owner.with_owner_term_ref(atom_word, |term| term.class())
    );
    assert_eq!(
        owner.owner_lexical_small(atom_word),
        owner.with_owner_term_ref(atom_word, |term| term.as_small())
    );
    assert_eq!(
        owner.owner_lexical_exact_probe(atom_word),
        owner.with_owner_term_ref(atom_word, old_exact_probe)
    );

    let unknown_atom = ExecutionWord::atom(crate::execution_word::MAX_ATOM_INDEX).unwrap();
    assert!(crate::atom_registry::resolve(crate::execution_word::MAX_ATOM_INDEX).is_none());
    assert_eq!(
        owner.owner_lexical_class(unknown_atom),
        owner.with_owner_term_ref(unknown_atom, |term| term.class())
    );
    assert_eq!(
        owner.owner_lexical_small(unknown_atom),
        owner.with_owner_term_ref(unknown_atom, |term| term.as_small())
    );
    assert_eq!(
        owner.owner_lexical_exact_probe(unknown_atom),
        owner.with_owner_term_ref(unknown_atom, old_exact_probe)
    );

    let non_value = ExecutionWord::non_value();
    assert_eq!(
        owner.owner_lexical_class(non_value),
        owner.with_owner_term_ref(non_value, |term| term.class())
    );
    assert_eq!(
        owner.owner_lexical_small(non_value),
        owner.with_owner_term_ref(non_value, |term| term.as_small())
    );
    assert_eq!(
        owner.owner_lexical_exact_probe(non_value),
        owner.with_owner_term_ref(non_value, old_exact_probe)
    );

    let interior = owner
        .direct_address_word_for_test(DirectSpace::Young, 1, DirectKind::Boxed)
        .unwrap();
    assert_eq!(
        owner.owner_lexical_class(interior),
        owner.with_owner_term_ref(interior, |term| term.class())
    );
    assert_eq!(
        owner.owner_lexical_small(interior),
        owner.with_owner_term_ref(interior, |term| term.as_small())
    );
    assert_eq!(
        owner.owner_lexical_exact_probe(interior),
        owner.with_owner_term_ref(interior, old_exact_probe)
    );

    owner.with_owner_term_read_loan(|loan| {
        for word in [
            root,
            small,
            nil,
            atom_word,
            unknown_atom,
            non_value,
            interior,
        ] {
            assert_eq!(
                loan.with_term_ref(word, old_exact_probe),
                owner.with_owner_term_ref(word, old_exact_probe)
            );
        }
        assert_eq!(
            loan.with_term_ref(root, old_exact_probe),
            owner.with_owner_term_ref(root, old_exact_probe)
        );
        assert_eq!(
            loan.with_term_ref_pair(root, small, |left, right| {
                (old_exact_probe(left), old_exact_probe(right))
            }),
            owner.with_owner_term_ref_pair(root, small, |left, right| {
                (old_exact_probe(left), old_exact_probe(right))
            })
        );
    });

    drop(domain);
    // Root storage is still present, but projection must reject its dead domain.
    assert_eq!(
        owner.owner_lexical_class(root),
        owner.with_owner_term_ref(root, |term| term.class())
    );
    assert_eq!(
        owner.owner_lexical_small(root),
        owner.with_owner_term_ref(root, |term| term.as_small())
    );
    assert_eq!(
        owner.owner_lexical_exact_probe(root),
        owner.with_owner_term_ref(root, old_exact_probe)
    );
    owner.with_owner_term_read_loan(|loan| {
        assert_eq!(
            loan.with_term_ref(root, old_exact_probe),
            owner.with_owner_term_ref(root, old_exact_probe)
        );
        assert_eq!(
            loan.with_term_ref(small, old_exact_probe),
            owner.with_owner_term_ref(small, old_exact_probe)
        );
    });
    for word in [small, nil, atom_word, unknown_atom] {
        assert_eq!(
            owner.owner_lexical_class(word),
            owner.with_owner_term_ref(word, |term| term.class())
        );
        assert_eq!(
            owner.owner_lexical_small(word),
            owner.with_owner_term_ref(word, |term| term.as_small())
        );
        assert_eq!(
            owner.owner_lexical_exact_probe(word),
            owner.with_owner_term_ref(word, old_exact_probe)
        );
    }
    owner.close();
}

#[test]
fn lazy_b5_validation_worklist_grows_within_original_bound() {
    let mut pending = BuildVec::new_in(capture_allocator());
    for index in 0..3 {
        push_b5_trace_work(
            &mut pending,
            3,
            (external_word(1), RelocationWordLocation::Root(index)),
        )
        .unwrap();
        assert_eq!(pending.len(), index + 1);
        assert!(pending.capacity() <= 3);
    }
    assert!(matches!(
        push_b5_trace_work(
            &mut pending,
            3,
            (external_word(1), RelocationWordLocation::Root(3))
        ),
        Err(B5RelocationRejection::TraversalBoundExceeded)
    ));
    assert_eq!(pending.len(), 3);
}

#[test]
fn b5_trace_worklist_skips_only_canonical_noop_words() {
    let mut pending = BuildVec::new_in(capture_allocator());
    let noops = [
        ExecutionWord::small(-1).unwrap(),
        ExecutionWord::atom(crate::execution_word::MAX_ATOM_INDEX).unwrap(),
        nil_word(),
        ExecutionWord::non_value(),
    ];
    for (index, word) in noops.into_iter().enumerate() {
        push_b5_trace_work(&mut pending, 8, (word, RelocationWordLocation::Root(index))).unwrap();
    }
    assert!(pending.is_empty());

    let invalid_atom = ExecutionWord::from_bits(
        ((u64::from(crate::execution_word::MAX_ATOM_INDEX) + 1) << crate::execution_word::TAG_BITS)
            | crate::execution_word::ExecutionPrimaryTag::Atom.bits(),
    );
    let invalid_special = ExecutionWord::from_bits(
        (2 << crate::execution_word::TAG_BITS)
            | crate::execution_word::ExecutionPrimaryTag::Special.bits(),
    );
    let direct = ExecutionWord::direct_address(8, DirectKind::Cons).unwrap();
    let external = external_word(1);
    for (index, word) in [invalid_atom, invalid_special, direct, external]
        .into_iter()
        .enumerate()
    {
        push_b5_trace_work(
            &mut pending,
            8,
            (word, RelocationWordLocation::Root(index + noops.len())),
        )
        .unwrap();
    }
    assert_eq!(pending.len(), 4);
    assert_eq!(pending[0].0, invalid_atom);
    assert_eq!(pending[1].0, invalid_special);
    assert_eq!(pending[2].0, direct);
    assert_eq!(pending[3].0, external);
    assert_eq!(pending[0].1, RelocationWordLocation::Root(4));
    assert_eq!(pending[1].1, RelocationWordLocation::Root(5));
    assert_eq!(pending[2].1, RelocationWordLocation::Root(6));
    assert_eq!(pending[3].1, RelocationWordLocation::Root(7));
}

#[test]
fn b5_trace_skipping_noops_preserves_fifo_failure_order() {
    let domain = Domain::new();
    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let source = LiveB5Source::open(&owner).unwrap();
    let invalid_atom = ExecutionWord::from_bits(
        ((u64::from(crate::execution_word::MAX_ATOM_INDEX) + 1) << crate::execution_word::TAG_BITS)
            | crate::execution_word::ExecutionPrimaryTag::Atom.bits(),
    );
    let outside_direct =
        ExecutionWord::direct_address(8, DirectKind::Cons).expect("aligned address");
    let small = ExecutionWord::small(7).unwrap();

    assert!(matches!(
        trace_b5_reachability(&source, &[small, outside_direct, invalid_atom]),
        Err(B5RelocationRejection::DirectOutsideOwner {
            location: RelocationWordLocation::Root(1),
        })
    ));
    assert!(matches!(
        trace_b5_reachability(&source, &[small, invalid_atom, outside_direct]),
        Err(B5RelocationRejection::InvalidExecutionWord {
            location: RelocationWordLocation::Root(1),
            error: ExecutionWordError::AtomIndexOutOfRange(index),
        }) if index == u64::from(crate::execution_word::MAX_ATOM_INDEX) + 1
    ));
}

#[test]
fn resource_builder_reserve_failure_contains_panicking_final_owner() {
    reset_test_lifecycle();
    let resource_drops = Arc::new(AtomicUsize::new(0));
    let panic_payload_drops = Arc::new(AtomicUsize::new(0));
    let payload: Arc<dyn crate::ErasedResource> = Arc::new(TestResourcePayload {
        closed: AtomicBool::new(false),
        close_calls: Arc::new(AtomicUsize::new(0)),
        drops: Arc::clone(&resource_drops),
        panic_payload_drops: Some(Arc::clone(&panic_payload_drops)),
    });
    let resource = ResourceRef::from_erased(payload, "panicking-builder-resource");
    arm_term_builder_resource_reserve_fault();

    let attempt = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        PreparedTermBuildPlan::build(0, move |builder, roots| {
            assert!(roots.is_empty());
            let value = builder.resource(resource)?;
            builder.select_result(value)
        })
    }));
    assert!(matches!(
        attempt,
        Ok(Err(RegionSetTermBuildRejection::Allocation))
    ));
    assert_eq!(resource_drops.load(Ordering::SeqCst), 1);
    assert_eq!(panic_payload_drops.load(Ordering::SeqCst), 0);
    assert_eq!(test_lifecycle().contained_resource_retirement_incidents, 1);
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
    payload_drops: Arc<AtomicUsize>,
}

impl crate::NativeResourceAllocationManifest for PanickingNativeAllocation {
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
        std::panic::panic_any(PanickingRetirementPayload {
            drops: Arc::clone(&self.payload_drops),
        });
    }
}

impl crate::NativeResourceAllocationManifest for TestNativeAllocation {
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

#[test]
fn small_binary_match_extraction_preserves_unaligned_bounds_and_fallback() {
    let make_source = || PreparedResidentBinaryMatchSource {
        root_alias_eligible: false,
        original_context_cursor: None,
        backing: PreparedResidentBinaryMatchBacking::Inline(OwnedBinaryBytes::from_vec(vec![
            0xff, 0x81, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef,
        ])),
        bit_len: 72,
        bit_position: 3,
        bit_end: 72,
    };
    for position in [0, 3, 8] {
        for bits in [0, 1, 7, 8, 16, 24, 32, 40, 48, 56, 60] {
            let mut source = make_source();
            assert!(source.set_bit_position(position));
            let expected = source.unsigned_at(position, bits, ResidentBinaryMatchFlags::default());
            let Some(PreparedResidentBinaryMatchValue::Small(value)) =
                source.get_integer(bits, ResidentBinaryMatchFlags::default())
            else {
                panic!("guaranteed fitting unsigned field must retain a scalar");
            };
            assert_eq!(NumBigInt::from(value), expected);
            assert_eq!(source.bit_position(), position + bits);
        }
    }
    for position in [0, 3, 8] {
        for (bits, flags) in [
            (61, ResidentBinaryMatchFlags::default()),
            (
                32,
                ResidentBinaryMatchFlags {
                    signed: true,
                    ..Default::default()
                },
            ),
            (
                32,
                ResidentBinaryMatchFlags {
                    little: true,
                    ..Default::default()
                },
            ),
            (
                32,
                ResidentBinaryMatchFlags {
                    native: true,
                    signed: true,
                    ..Default::default()
                },
            ),
        ] {
            let mut source = make_source();
            assert!(source.set_bit_position(position));
            let magnitude = source.unsigned_at(position, bits, flags);
            let expected = if flags.signed && magnitude.bit(bits - 1) {
                magnitude - (NumBigInt::from(1_u8) << usize::try_from(bits).unwrap())
            } else {
                magnitude
            };
            let Some(PreparedResidentBinaryMatchValue::Integer(value)) =
                source.get_integer(bits, flags)
            else {
                panic!("non-scalar field must retain the arbitrary-width conversion");
            };
            assert_eq!(value, expected);
            assert_eq!(source.bit_position(), position + bits);
        }
    }
    let mut source = make_source();
    assert!(
        source
            .get_integer(70, ResidentBinaryMatchFlags::default())
            .is_none()
    );
    assert_eq!(source.bit_position(), 3);
    assert!(source.set_bit_position(72));
    assert!(matches!(
        source.get_integer(0, ResidentBinaryMatchFlags::default()),
        Some(PreparedResidentBinaryMatchValue::Small(0))
    ));
    assert!(
        source
            .get_integer(8, ResidentBinaryMatchFlags::default())
            .is_none()
    );
    assert_eq!(source.bit_position(), 72);
}

#[test]
fn retained_binary_range_preserves_captured_backing_and_checked_copy_policy() {
    let bytes: Arc<[u8]> = (0_u8..160).collect::<Vec<_>>().into();
    let descriptor = ResidentBinaryLeaseDescriptor::try_from_storage(
        BinaryLeaseGeneration::Young,
        BinaryStorage::ordinary(bytes.clone()),
    )
    .unwrap_or_else(|_| panic!("shared binary owner admission must succeed"));
    let captured = RetainedBinaryRange::from_source(
        RetainedBinaryRangeOrigin::Source,
        PreparedResidentBinaryMatchSource {
            root_alias_eligible: false,
            original_context_cursor: None,
            backing: PreparedResidentBinaryMatchBacking::Leased {
                descriptor: BinaryMatchLease::Owned(descriptor),
                bit_start: 16,
            },
            bit_len: 32,
            bit_position: 0,
            bit_end: 32,
        },
    )
    .unwrap();
    drop(bytes);
    assert_eq!(captured.bytes(), &[2, 3, 4, 5]);
    assert!(captured.checked_byte_subrange(4, 1).is_none());
    assert!(captured.checked_byte_subrange(usize::MAX, 1).is_none());
    let checked = captured.checked_byte_subrange(1, 2).unwrap();
    assert_eq!(checked.bytes(), &[3, 4]);
    let constructed = RetainedBinaryRange::try_from_shared_bytes(Arc::from([7_u8; 80])).unwrap();
    let small_parent = RetainedBinaryRange::try_from_shared_bytes(Arc::from(&b"etf"[..])).unwrap();
    let small_child = small_parent.checked_byte_subrange(1, 1).unwrap();
    assert_eq!(small_parent.bytes(), b"etf");
    assert_eq!(small_child.bytes(), b"t");
    assert!(small_parent.refc_info().is_none());
    assert!(
        RetainedBinaryRange::try_from_shared_bytes(Arc::from([]))
            .unwrap()
            .bytes()
            .is_empty()
    );
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let whole = builder.retained_binary_range(&captured)?;
        let small = builder.retained_binary_range(&checked)?;
        let large = builder.retained_binary_range(&constructed)?;
        let constructed_small = builder.retained_binary_range(&small_child)?;
        let tuple = builder.tuple(&[whole, small, large, constructed_small])?;
        builder.select_result(tuple)
    })
    .unwrap();
    drop(captured);
    drop(checked);
    drop(constructed);
    let TermBuildNode::Binary {
        bit_start,
        payload: Some(TermBuildBinaryPayload::Leased(descriptor)),
        ..
    } = &plan.nodes[0]
    else {
        panic!("captured binary must retain its source");
    };
    assert_eq!(*bit_start, 16);
    assert_eq!(descriptor.owner.retained_byte_charge(), 160);
    assert_eq!(&descriptor.owner.accessible_bytes()[2..6], &[2, 3, 4, 5]);
    assert!(matches!(
        &plan.nodes[1],
        TermBuildNode::Binary {
            payload: Some(TermBuildBinaryPayload::Inline(_)),
            ..
        }
    ));
    assert!(matches!(
        &plan.nodes[2],
        TermBuildNode::Binary {
            payload: Some(TermBuildBinaryPayload::Leased(_)),
            ..
        }
    ));
    let TermBuildNode::Binary {
        payload: Some(TermBuildBinaryPayload::Inline(bytes)),
        ..
    } = &plan.nodes[3]
    else {
        panic!("constructed small subbinary must stay inline");
    };
    assert_eq!(bytes.bytes, b"t");
}

#[test]
fn retained_binary_range_keeps_small_native_source_until_plan_retirement() {
    let drops = Arc::new(AtomicUsize::new(0));
    let range = RetainedBinaryRange::try_from_native_resource(native_binary_lease(
        vec![41; 8],
        drops.clone(),
    ))
    .unwrap();
    assert!(range.native_resource_lease().is_some());
    let checked = range.checked_byte_subrange(0, 8).unwrap();
    assert!(checked.native_resource_lease().is_none());
    let original = PreparedTermBuildPlan::build(0, |builder, _| {
        let binary = builder.retained_binary_range(&range)?;
        let marker = builder.atom(Atom::known("ok"))?;
        let result = builder.tuple(&[binary, marker])?;
        builder.select_result(result)
    })
    .unwrap();
    let copied = PreparedTermBuildPlan::build(0, |builder, _| {
        let binary = builder.retained_binary_range(&checked)?;
        builder.select_result(binary)
    })
    .unwrap();
    drop(range);
    drop(checked);
    assert_eq!(drops.load(std::sync::atomic::Ordering::SeqCst), 0);
    let source_pointer = match &original.nodes[0] {
        TermBuildNode::Binary {
            payload: Some(TermBuildBinaryPayload::Leased(descriptor)),
            ..
        } => descriptor.owner.accessible_bytes().as_ptr(),
        _ => panic!("the original plan keeps its native source"),
    };
    let (original, rejection) = match original
        .prepare_same_vm_process_term_build_with_transient_pins_recovering(
            |_| -> Result<AtomIndex, &'static str> {
                panic!("scratch refusal precedes atom resolution")
            },
            usize::MAX,
            1,
        ) {
        Ok(_) => panic!("overflowing transient scratch must refuse"),
        Err(failure) => failure,
    };
    assert!(matches!(
        rejection,
        TermBuildPlanPreparationRejection::Allocation
    ));
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    let (original, rejection) = match original
        .prepare_same_vm_process_term_build_with_transient_pins_recovering(
            |_| -> Result<AtomIndex, &'static str> { Err("atom refusal") },
            0,
            0,
        ) {
        Ok(_) => panic!("the atom resolver must refuse"),
        Err(failure) => failure,
    };
    assert!(matches!(
        rejection,
        TermBuildPlanPreparationRejection::AtomResolution("atom refusal")
    ));
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    let TermBuildNode::Binary {
        payload: Some(TermBuildBinaryPayload::Leased(descriptor)),
        ..
    } = &original.nodes[0]
    else {
        panic!("refusal returns the original native source");
    };
    assert_eq!(descriptor.owner.accessible_bytes().as_ptr(), source_pointer);
    assert_eq!(descriptor.owner.accessible_bytes(), &[41; 8]);
    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(original))).is_ok());
    assert_eq!(drops.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(matches!(
        &copied.nodes[0],
        TermBuildNode::Binary {
            payload: Some(TermBuildBinaryPayload::Inline(_)),
            ..
        }
    ));
    drop(copied);
    assert_eq!(drops.load(std::sync::atomic::Ordering::SeqCst), 1);

    let repacked_drops = Arc::new(AtomicUsize::new(0));
    let descriptor = ResidentBinaryLeaseDescriptor::try_from_storage(
        BinaryLeaseGeneration::Young,
        BinaryStorage::native_resource(native_binary_lease(
            vec![0xa5; 160],
            repacked_drops.clone(),
        )),
    )
    .unwrap_or_else(|_| panic!("native binary owner admission must succeed"));
    let unaligned = RetainedBinaryRange::from_source(
        RetainedBinaryRangeOrigin::Source,
        PreparedResidentBinaryMatchSource {
            root_alias_eligible: false,
            original_context_cursor: None,
            backing: PreparedResidentBinaryMatchBacking::Leased {
                descriptor: BinaryMatchLease::Owned(descriptor),
                bit_start: 3,
            },
            bit_len: 800,
            bit_position: 0,
            bit_end: 800,
        },
    )
    .unwrap();
    let large = unaligned.checked_byte_subrange(2, 80).unwrap();
    assert!(large.native_resource_lease().is_some());
    assert_eq!(large.refc_info().unwrap().size, 160);
    drop(unaligned);
    assert_eq!(repacked_drops.load(std::sync::atomic::Ordering::SeqCst), 0);
    drop(large);
    assert_eq!(repacked_drops.load(std::sync::atomic::Ordering::SeqCst), 1);
}

fn native_binary_lease(bytes: Vec<u8>, drops: Arc<AtomicUsize>) -> NativeResourceBinaryLease {
    native_binary_lease_from_allocation(native_binary_allocation(bytes, drops))
}

fn panicking_native_binary_lease(
    drops: Arc<AtomicUsize>,
    payload_drops: Arc<AtomicUsize>,
) -> NativeResourceBinaryLease {
    let allocation =
        crate::NativeResourceAllocationLease::from_manifest(Arc::new(PanickingNativeAllocation {
            bytes: vec![0x51; 1_024].into_boxed_slice(),
            reference: Ref::external(
                erly_symbols::Ref::new(Atom::known("nonode@nohost"), 0, &[74, 0, 0])
                    .expect("test reference"),
            ),
            drops,
            payload_drops,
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

    fn sealed_structural_map(
        &self,
        shape: FragmentObjectShape,
        pairs: &[(i64, i64)],
        root_count: usize,
    ) -> (SealedUniqueFragment, Weak<()>) {
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let field_count = pairs.len().checked_mul(2).unwrap();
        let kind = match shape {
            FragmentObjectShape::FlatMap => ObjectKind::FlatMap,
            FragmentObjectShape::HamtMap => ObjectKind::HamtMap,
            _ => panic!("structural map fixture requires a map shape"),
        };
        let mut words = vec![
            proof
                .fragment_header(kind, u64::try_from(field_count).unwrap())
                .unwrap(),
        ];
        for (key, value) in pairs {
            words.push(proof.fragment_small(*key).unwrap());
            words.push(proof.fragment_small(*value).unwrap());
        }
        let structural = proof.structural_fragment_segment(
            segment,
            WordCount::new(u64::try_from(words.len()).unwrap()).unwrap(),
            words,
            vec![proof.fragment_object_start(WordOffset::new(0).unwrap(), shape)],
        );
        let root = proof.fragment_root_location(
            FragmentRootShape::Boxed,
            segment,
            WordOffset::new(0).unwrap(),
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

    fn sealed_nested_flat_maps(&self) -> (SealedUniqueFragment, Weak<()>) {
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let inner = proof.fragment_local(
            FragmentReferenceKind::Boxed,
            segment,
            WordOffset::new(3).unwrap(),
        );
        let structural = proof.structural_fragment_segment(
            segment,
            WordCount::new(6).unwrap(),
            vec![
                proof.fragment_header(ObjectKind::FlatMap, 2).unwrap(),
                inner,
                proof.fragment_small(30).unwrap(),
                proof.fragment_header(ObjectKind::FlatMap, 2).unwrap(),
                proof.fragment_small(1).unwrap(),
                proof.fragment_small(10).unwrap(),
            ],
            vec![
                proof.fragment_object_start(
                    WordOffset::new(0).unwrap(),
                    FragmentObjectShape::FlatMap,
                ),
                proof.fragment_object_start(
                    WordOffset::new(3).unwrap(),
                    FragmentObjectShape::FlatMap,
                ),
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
        let mut words = Vec::with_capacity(depth * 3);
        let mut starts = Vec::with_capacity(depth);
        for index in 0..depth {
            let offset = index * 3;
            starts.push(proof.fragment_object_start(
                WordOffset::new(u64::try_from(offset).unwrap()).unwrap(),
                shape,
            ));
            words.push(proof.fragment_header(kind, 2).unwrap());
            words.push(proof.fragment_small(0).unwrap());
            if index + 1 == depth {
                words.push(proof.fragment_small(91).unwrap());
            } else {
                words.push(proof.fragment_local(
                    FragmentReferenceKind::Boxed,
                    segment,
                    WordOffset::new(u64::try_from(offset + 3).unwrap()).unwrap(),
                ));
            }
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
            .acquire_magic(&source, segment, WordOffset::new(4).unwrap())
            .unwrap();
        drop(source);
        let magic = proof.fragment_local(
            FragmentReferenceKind::Boxed,
            segment,
            WordOffset::new(3).unwrap(),
        );
        let small = proof.fragment_small(1).unwrap();
        let (key, value) = if magic_is_key {
            (magic, small)
        } else {
            (small, magic)
        };
        let structural = proof.structural_fragment_segment(
            segment,
            WordCount::new(5).unwrap(),
            vec![
                proof.fragment_header(ObjectKind::FlatMap, 2).unwrap(),
                key,
                value,
                proof.fragment_header(ObjectKind::MagicRef, 1).unwrap(),
                proof.fragment_lease_id(id.get()).unwrap(),
            ],
            vec![
                proof.fragment_object_start(
                    WordOffset::new(0).unwrap(),
                    FragmentObjectShape::FlatMap,
                ),
                proof.fragment_object_start(
                    WordOffset::new(3).unwrap(),
                    FragmentObjectShape::MagicRef,
                ),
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
        let proof = execution_word_proof();
        let first = SegmentId::new(1).unwrap();
        let second = SegmentId::new(2).unwrap();
        let module = crate::atom_registry::intern("fragment_record_module").index();
        let name = crate::atom_registry::intern("fragment_record_name").index();
        let field_low = crate::atom_registry::intern("fragment_record_field_low").index();
        let field_high = crate::atom_registry::intern("fragment_record_field_high").index();
        let value_atom = crate::atom_registry::intern("fragment_record_value_atom").index();
        assert!(field_low < field_high);
        let first_words = vec![
            proof.fragment_header(ObjectKind::NativeRecord, 9).unwrap(),
            proof.fragment_atom(module).unwrap(),
            proof.fragment_atom(name).unwrap(),
            proof.fragment_bigint_limb(1),
            proof.fragment_atom(field_high).unwrap(),
            proof.fragment_atom(field_low).unwrap(),
            proof.fragment_atom(field_high).unwrap(),
            proof.fragment_local(
                crate::execution_word::FragmentReferenceKind::Boxed,
                second,
                WordOffset::new(0).unwrap(),
            ),
            proof.fragment_small(42).unwrap(),
            proof.fragment_local(
                crate::execution_word::FragmentReferenceKind::Boxed,
                second,
                WordOffset::new(0).unwrap(),
            ),
            proof.fragment_header(ObjectKind::NativeRecord, 3).unwrap(),
            proof.fragment_atom(module).unwrap(),
            proof.fragment_atom(name).unwrap(),
            proof.fragment_bigint_limb(0),
        ];
        let first_structural = proof.structural_fragment_segment(
            first,
            WordCount::new(first_words.len() as u64).unwrap(),
            first_words,
            vec![
                proof.fragment_object_start(
                    WordOffset::new(0).unwrap(),
                    FragmentObjectShape::NativeRecord,
                ),
                proof.fragment_object_start(
                    WordOffset::new(10).unwrap(),
                    FragmentObjectShape::NativeRecord,
                ),
            ],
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
        let roots = [(first, 0), (first, 0), (first, 10), (second, 0)]
            .into_iter()
            .map(|(segment, offset)| {
                proof.fragment_root_location(
                    FragmentRootShape::Boxed,
                    segment,
                    WordOffset::new(offset).unwrap(),
                )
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

    fn sealed_native_record_chain(&self, depth: usize) -> SealedUniqueFragment {
        assert!(depth > 0);
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let module = crate::atom_registry::intern("fragment_chain_module").index();
        let name = crate::atom_registry::intern("fragment_chain_name").index();
        let field = crate::atom_registry::intern("fragment_chain_field").index();
        let mut words = Vec::with_capacity(depth * 6);
        let mut starts = Vec::with_capacity(depth);
        for index in 0..depth {
            let offset = index * 6;
            starts.push(proof.fragment_object_start(
                WordOffset::new(offset as u64).unwrap(),
                FragmentObjectShape::NativeRecord,
            ));
            words.extend([
                proof.fragment_header(ObjectKind::NativeRecord, 5).unwrap(),
                proof.fragment_atom(module).unwrap(),
                proof.fragment_atom(name).unwrap(),
                proof.fragment_bigint_limb(0),
                proof.fragment_atom(field).unwrap(),
                if index + 1 == depth {
                    proof.fragment_nil()
                } else {
                    proof.fragment_local(
                        crate::execution_word::FragmentReferenceKind::Boxed,
                        segment,
                        WordOffset::new((offset + 6) as u64).unwrap(),
                    )
                },
            ]);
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

// Check physical storage independently from the requested-byte receipt.
// Amortized capacity and vacant typed-record storage are real allocation.
fn assert_fragment_reserved_geometry(owner: &RegionSetOwner, young_capacity: usize) -> usize {
    let source = LiveB5Source::open(owner).unwrap();
    let descriptor = source.descriptor;
    assert_eq!(descriptor.young_capacity, young_capacity);
    let mut layout = Layout::new::<B5Header>();
    for section in [
        Layout::new::<CanonicalDescriptor>(),
        Layout::array::<ObjectStorageWord>(descriptor.young_capacity).unwrap(),
        Layout::array::<u8>(descriptor.young_capacity.div_ceil(STARTS_PER_BYTE)).unwrap(),
        Layout::array::<ObjectStorageWord>(descriptor.old_capacity).unwrap(),
        Layout::array::<u8>(descriptor.old_capacity.div_ceil(STARTS_PER_BYTE)).unwrap(),
        Layout::array::<ColdDescriptorSlot>(descriptor.cold_capacity).unwrap(),
    ] {
        layout = layout.extend(section).unwrap().0;
    }
    for kind in source.record_kinds() {
        layout = layout.extend(kind.layout()).unwrap().0;
    }
    let vacant_record_extent = DescriptorRecordKind::ALL
        .iter()
        .map(|kind| kind.layout().size() + kind.layout().align() - 1)
        .max()
        .unwrap();
    let reserve = (descriptor.cold_capacity - descriptor.cold_len) * vacant_record_extent;
    let record_end = layout.size();
    layout = layout
        .extend(Layout::array::<u8>(reserve).unwrap())
        .unwrap()
        .0;
    let expected_bytes = layout.pad_to_align().size();
    assert_eq!(
        source.unused_record_reserve().unwrap(),
        expected_bytes - record_end
    );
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
        .detach_fragment_root_batch(&domain.lease, &installed.exported_roots)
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
fn fused_module_literal_preparation_is_move_only_and_thread_bound() {
    let _ = <PhantomData<PreparedModuleLiteralTermBuild> as AmbiguousIfClone<_>>::proof;
    let _ = <PhantomData<PreparedModuleLiteralTermBuild> as AmbiguousIfSend<_>>::proof;
    let _ = <PhantomData<PreparedModuleLiteralTermBuild> as AmbiguousIfSync<_>>::proof;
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
    // Shared literal aliases and the enclosing record publish together.
    // The explicit vacant tail fits the complete tuple/cons graph.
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
                hamt_descriptors: Box::new([]),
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
            let commit = if inject_refusal {
                let (prepared, rejection) = owner
                    .try_install_shared_literal_record_build(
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
                    )
                    .err()
                    .expect("the combined graph refuses before its sole write");
                assert_eq!(
                    rejection,
                    RegionSetFragmentInstallRejection::PreparationPanicked
                );
                assert_eq!(owner_projection_state(&owner), before);
                assert_eq!(
                    domain.lease.fragment_lifecycle_snapshot_for_test(),
                    lifecycle
                );
                assert_eq!(prepared.imported.roles.len(), 2);
                assert_eq!(prepared.imported.shared.len(), 1);
                let commit = owner
                    .install_prepared_same_vm_module_literal_term_build(
                        &domain.lease,
                        Box::new(roots),
                        prepared,
                        RegionSetFragmentInstallVHeapBase::default(),
                    )
                    .unwrap();
                (commit.exported_root, commit.rewritten_existing_roots[0])
            } else {
                let commit = owner
                    .try_install_prepared_record_build(
                        &domain.lease,
                        &roots,
                        prepared,
                        RegionSetFragmentInstallVHeapBase::default(),
                        |_| {},
                    )
                    .unwrap_or_else(|_| panic!("qualified shared record must prepare"))
                    .unwrap_or_else(|_| panic!("the complete direct graph fits its vacant tail"));
                assert!(commit.rewritten_existing_roots.is_none());
                assert!(!commit.retirement_incident);
                let after = owner_projection_state(&owner);
                assert_eq!(after.base_address, before.base_address);
                assert_eq!(after.requested_bytes, before.requested_bytes);
                assert_eq!(after.descriptor.old_len, before.descriptor.old_len);
                assert_eq!(
                    after.descriptor.cold_len,
                    before.descriptor.cold_len + usize::from(empty_map)
                );
                assert_eq!(commit.constructed_objects, if empty_map { 2 } else { 4 });
                assert_eq!(commit.constructed_words, if empty_map { 4 } else { 10 });
                assert_eq!(commit.replacement_young_binary_words, 0);
                assert_eq!(commit.replacement_old_binary_words, 0);
                for root in roots {
                    owner.with_term_ref(&domain.lease, root, |_| ()).unwrap();
                }
                (commit.exported_root, source)
            };
            owner
                .with_term_ref(&domain.lease, commit.0, |tuple| {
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
                            if empty_map {
                                let Some(ResidentDescriptorView::FlatMap(map)) =
                                    literal.external_descriptor().unwrap()
                                else {
                                    panic!("the activated empty map retains its Flat descriptor")
                                };
                                assert_eq!(map.pair_count, 0);
                                assert!(map.children.slots.is_empty());
                                return;
                            }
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
                .with_term_ref(&domain.lease, commit.1, |source| {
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

#[test]
fn fused_tuple_update_charges_only_new_binary_descriptors() {
    for build_binary in [false, true] {
        let domain = Domain::new();
        let fixture = binary_graph_fixture(&domain);
        let mut owner = fixture.owner;
        let mut roots = fixture.roots;
        if !build_binary {
            let descriptor = LiveB5Source::open(&owner).unwrap().descriptor;
            let grown = match owner.grow_stopped(
                roots,
                B5Growth {
                    young_capacity: descriptor.young_len + 16,
                    old_capacity: descriptor.old_capacity,
                    cold_capacity: descriptor.cold_capacity,
                },
            ) {
                Ok(grown) => grown,
                Err(failure) => panic!("fixture growth refused: {:?}", failure.rejection),
            };
            owner = grown.owner;
            roots = grown.roots;
        }
        let before = owner_projection_state(&owner);
        let base = owner.scan_binary_vheap(&roots).unwrap();
        assert_eq!(base.young_words, 128);
        assert_eq!(base.old_words, 128);
        let make_plan = |local: bool| {
            PreparedTermBuildPlan::build(2, |builder, roots| {
                let source = builder.existing(roots.get(0).unwrap())?;
                let old_binary = builder.existing(roots.get(1).unwrap())?;
                let updated = builder.tuple_update(source, 4, &[(3, old_binary)])?;
                let result = if build_binary {
                    let binary = builder.binary(OwnedBinaryBytes::from_vec(vec![0x73; 128]))?;
                    builder.tuple(&[updated, binary])?
                } else {
                    updated
                };
                builder.select_result(result)
            })
            .unwrap()
            .prepare_same_vm_native_record_term_build(
                crate::PreparedModuleLiteralValueBatch::empty(),
                |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                TermBuildRootMap::from_complete_inventory_ordinals(
                    if local { 2 } else { roots.len() },
                    if local {
                        Box::new([0, 1])
                    } else {
                        Box::new([0, 3])
                    },
                )
                .unwrap(),
            )
            .unwrap()
        };
        if !build_binary {
            for fault in [
                OwnedTermImportBatchFaultPoint::BeforeOutputScratch,
                OwnedTermImportBatchFaultPoint::BeforeSourceTransitScratch,
                OwnedTermImportBatchFaultPoint::AfterCumulativeLayout,
                OwnedTermImportBatchFaultPoint::Copy(
                    FragmentHeapCopyFaultPoint::AfterCandidateValidation,
                ),
                OwnedTermImportBatchFaultPoint::Copy(FragmentHeapCopyFaultPoint::BeforeFinalMatch),
                OwnedTermImportBatchFaultPoint::Copy(FragmentHeapCopyFaultPoint::BeforeSwap),
            ] {
                let refused = owner.install_prepared_same_vm_module_literal_term_build_with_fault(
                    &domain.lease,
                    roots.clone(),
                    make_plan(false),
                    RegionSetFragmentInstallVHeapBase {
                        young_binary_words: base.young_words,
                        old_binary_words: base.old_words,
                    },
                    fault,
                );
                assert!(
                    refused.is_err(),
                    "fitting transaction must refuse at {fault:?}"
                );
                assert_eq!(owner_projection_state(&owner), before);
                assert_eq!(owner.scan_binary_vheap(&roots).unwrap(), base);
            }
        }
        let prepared = if build_binary {
            let local = [roots[0], roots[3]];
            let mut pending = match owner.try_install_prepared_record_build(
                &domain.lease,
                &local,
                make_plan(true),
                RegionSetFragmentInstallVHeapBase {
                    young_binary_words: base.young_words,
                    old_binary_words: base.old_words,
                },
                |_| {},
            ) {
                Ok(Err(pending)) => pending,
                Ok(Ok(_)) => panic!("a new binary must retain the record cohort for inventory"),
                Err((_, rejection)) => panic!("local record attempt refused: {rejection:?}"),
            };
            assert_eq!(owner_projection_state(&owner), before);
            assert!(matches!(
                pending.rebind_record_roots(
                    &local,
                    &roots,
                    TermBuildRootMap::from_complete_inventory_ordinals(roots.len(), Box::new([0]),)
                        .unwrap(),
                ),
                Err(RegionSetTermBuildRejection::InvalidBuiltTerm)
            ));
            let mut wrong = roots.to_vec();
            wrong[3] = ExecutionWord::small(97).unwrap();
            assert!(matches!(
                pending.rebind_record_roots(
                    &local,
                    &wrong,
                    TermBuildRootMap::from_complete_inventory_ordinals(
                        roots.len(),
                        Box::new([0, 3]),
                    )
                    .unwrap(),
                ),
                Err(RegionSetTermBuildRejection::InvalidBuiltTerm)
            ));
            assert_eq!(owner_projection_state(&owner), before);
            assert_eq!(owner.scan_binary_vheap(&roots).unwrap(), base);
            pending
                .rebind_record_roots(
                    &local,
                    &roots,
                    TermBuildRootMap::from_complete_inventory_ordinals(
                        roots.len(),
                        Box::new([0, 3]),
                    )
                    .unwrap(),
                )
                .unwrap();
            pending
        } else {
            make_plan(false)
        };
        let commit = owner
            .install_prepared_same_vm_module_literal_term_build(
                &domain.lease,
                roots.clone(),
                prepared,
                RegionSetFragmentInstallVHeapBase {
                    young_binary_words: base.young_words,
                    old_binary_words: base.old_words,
                },
            )
            .unwrap();
        if !build_binary {
            let after = owner_projection_state(&owner);
            assert_eq!(after.base_address, before.base_address);
            assert_eq!(after.requested_bytes, before.requested_bytes);
            assert_eq!(after.descriptors, before.descriptors);
            assert_eq!(after.descriptor.cold_len, before.descriptor.cold_len);
            assert_eq!(after.descriptor.young_len, before.descriptor.young_len + 5);
            assert_eq!(commit.rewritten_existing_roots, roots);
        } else {
            assert_ne!(
                owner_projection_state(&owner).base_address,
                before.base_address
            );
        }
        let added = if build_binary { 16 } else { 0 };
        assert_eq!(
            commit.report.replacement_young_binary_words,
            base.young_words + added
        );
        assert_eq!(commit.report.replacement_old_binary_words, base.old_words);
        assert_eq!(commit.report.imported_young_binary_words, 0);
        let reachable = owner.scan_binary_vheap(&[commit.exported_root]).unwrap();
        assert_eq!(reachable.young_words, base.young_words + added);
        assert_eq!(reachable.old_words, base.old_words);
        assert_eq!(reachable.young_leases, 1 + usize::from(build_binary));
        assert_eq!(reachable.old_leases, 1);
        owner
            .with_owner_term_ref(commit.exported_root, |result| {
                if build_binary {
                    result
                        .with_tuple_element(1, |binary| {
                            assert_eq!(
                                binary.copy_aligned_bitstring_bytes().unwrap().unwrap(),
                                vec![0x73; 128]
                            );
                        })
                        .unwrap()
                        .unwrap();
                } else {
                    assert_eq!(result.tuple_arity().unwrap(), Some(4));
                    result
                        .with_tuple_element(0, |binary| {
                            assert_eq!(
                                binary.copy_aligned_bitstring_bytes().unwrap().unwrap(),
                                vec![0x5a; 128]
                            );
                        })
                        .unwrap()
                        .unwrap();
                    result
                        .with_tuple_element(3, |binary| {
                            assert_eq!(
                                binary.copy_aligned_bitstring_bytes().unwrap().unwrap(),
                                vec![0x5a; 256]
                            );
                        })
                        .unwrap()
                        .unwrap();
                }
            })
            .unwrap();
        if !build_binary {
            let local = [roots[0], roots[3]];
            let before_append = owner_projection_state(&owner);
            let appended = match owner.try_install_prepared_record_build(
                &domain.lease,
                &local,
                make_plan(true),
                RegionSetFragmentInstallVHeapBase {
                    young_binary_words: base.young_words,
                    old_binary_words: base.old_words,
                },
                |_| {},
            ) {
                Ok(Ok(commit)) => commit,
                Ok(Err(_)) => panic!("the fitting local record must append"),
                Err((_, rejection)) => panic!("local record append refused: {rejection:?}"),
            };
            let after_append = owner_projection_state(&owner);
            assert_eq!(after_append.base_address, before_append.base_address);
            assert_eq!(after_append.requested_bytes, before_append.requested_bytes);
            assert_eq!(
                after_append.descriptor.cold_len,
                before_append.descriptor.cold_len
            );
            assert!(appended.rewritten_existing_roots.is_none());
            assert_eq!(appended.replacement_young_binary_words, base.young_words);
            assert_eq!(appended.replacement_old_binary_words, base.old_words);
            let mut alias = ExecutionWord::nil();
            owner
                .project_owner_tuple_element_into(appended.exported_root, 3, &mut alias)
                .unwrap();
            assert_eq!(
                alias, local[1],
                "the old binary stays an exact physical alias"
            );
            assert_eq!(owner.scan_binary_vheap(&roots).unwrap(), base);
        }
        owner.close();
    }
}

#[test]
fn native_record_term_build_publishes_metadata_and_fields_together() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _roots| {
        let module = builder.atom(Atom::known("record_builder_module"))?;
        let name = builder.atom(Atom::known("record_builder_name"))?;
        let field_name = builder.atom(Atom::known("record_builder_field"))?;
        let field_value = builder.small(29)?;
        let record = builder.native_record(module, name, true, &[(field_name, field_value)])?;
        builder.select_result(record)
    })
    .unwrap();
    let root_map = TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap();
    let prepared = plan
        .prepare_same_vm_native_record_term_build(
            crate::PreparedModuleLiteralValueBatch::empty(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
            root_map,
        )
        .unwrap();
    let commit = owner
        .install_prepared_same_vm_module_literal_term_build(
            &domain.lease,
            Box::new([]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let DecodedExecutionWord::External(reference) = commit.exported_root.decode().unwrap() else {
        panic!("a native record term build publishes one cold descriptor");
    };
    let descriptor = owner
        .descriptor_reference(NonZeroU32::new(reference.owner_slot()).unwrap())
        .unwrap();
    let ResidentDescriptorView::NativeRecord(record) =
        owner.project_descriptor(descriptor).unwrap()
    else {
        panic!("the published descriptor retains native-record kind");
    };
    assert_eq!(record.module.atom().as_str(), "record_builder_module");
    assert_eq!(record.name.atom().as_str(), "record_builder_name");
    assert!(record.is_exported);
    assert_eq!(
        record.field_names[0].atom().as_str(),
        "record_builder_field"
    );
    assert_eq!(
        record.children.slots.as_ref(),
        [ExecutionWord::small(29).unwrap()]
    );
    let lexical = RegionSetTermRef {
        owner: &owner,
        word: commit.exported_root,
        source: None,
        _thread_bound: PhantomData,
    };
    assert_eq!(
        lexical
            .with_native_record_field(&Atom::known("record_builder_field"), |field| {
                field.as_small()
            })
            .unwrap(),
        Some(Some(29))
    );
    assert!(
        lexical
            .with_native_record_field(&Atom::known("missing"), |_| ())
            .unwrap()
            .is_none()
    );
    owner.close();
}

#[test]
fn fitting_float_term_tail_preserves_aliases_and_capacity_miss() {
    let domain = Domain::new();
    let make_plan = || {
        PreparedTermBuildPlan::build(0, |builder, _| {
            let float = builder.float(-1.25)?;
            let tuple = builder.tuple(&[float, float])?;
            builder.select_result(tuple)
        })
        .unwrap()
        .prepare_same_vm_process_term_build(
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
        )
        .unwrap()
    };
    for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(matches!(
            PreparedTermBuildPlan::build(0, |builder, _| {
                let float = builder.float(value)?;
                builder.select_result(float)
            }),
            Err(RegionSetTermBuildRejection::Capacity)
        ));
    }
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let before = owner_projection_state(&owner);
    let plan = match owner.try_install_prepared_term_tail_build(
        &domain.lease,
        &[],
        make_plan(),
        RegionSetFragmentInstallVHeapBase::default(),
    ) {
        Ok(Err(plan)) => plan,
        Ok(Ok(_)) => panic!("an empty owner cannot append the compound float"),
        Err((_, rejection)) => panic!("float append refusal: {rejection:?}"),
    };
    assert_eq!(owner_projection_state(&owner), before);
    let grown = owner
        .grow_stopped_inner(
            Some(&domain.lease),
            Box::new([]),
            B5Growth {
                young_capacity: 16,
                old_capacity: 0,
                cold_capacity: 2,
            },
            RelocationFaultSelector::default(),
        )
        .unwrap_or_else(|failure| panic!("float reserve: {:?}", failure.rejection));
    owner = grown.owner;
    let before = owner_projection_state(&owner);
    let commit = match owner.try_install_prepared_term_tail_build(
        &domain.lease,
        &[],
        plan,
        RegionSetFragmentInstallVHeapBase::default(),
    ) {
        Ok(Ok(commit)) => commit,
        Ok(Err(_)) => panic!("reserved float and tuple must append"),
        Err((_, rejection)) => panic!("reserved float refusal: {rejection:?}"),
    };
    assert!(commit.rewritten_existing_roots.is_none());
    assert_eq!(
        owner_projection_state(&owner).base_address,
        before.base_address
    );
    owner
        .with_owner_term_ref(commit.exported_root, |term| {
            let first = term
                .with_tuple_element(0, |field| {
                    assert_eq!(field.exact_f64().unwrap(), Some(-1.25));
                    field.word
                })
                .unwrap()
                .unwrap();
            let second = term
                .with_tuple_element(1, |field| {
                    assert_eq!(field.exact_f64().unwrap(), Some(-1.25));
                    field.word
                })
                .unwrap()
                .unwrap();
            assert_eq!(first, second);
        })
        .unwrap();
    owner.close();
}

#[test]
fn fitting_native_record_term_tail_preserves_roots_and_field_aliases() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let seed = PreparedTermBuildPlan::build(0, |builder, _| {
        let value = builder.small(29)?;
        let tuple = builder.tuple(&[value])?;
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
    let mut roots = vec![seed.exported_root];
    let make_plan = |mixed| {
        PreparedTermBuildPlan::build(1, |builder, local| {
            let module = builder.atom(Atom::known("record_builder_module"))?;
            let name = builder.atom(Atom::known("record_builder_name"))?;
            let field = builder.atom(Atom::known("record_builder_field"))?;
            let nested_field = builder.atom(Atom::known("record_builder_nested"))?;
            let alias = builder.existing(local.get(0).unwrap())?;
            let nested = if mixed {
                builder.tuple(&[alias])?
            } else {
                alias
            };
            let record = builder.native_record(
                module,
                name,
                true,
                &[(field, alias), (nested_field, nested)],
            )?;
            builder.select_result(record)
        })
        .unwrap()
        .prepare_same_vm_process_term_build(
            |atom: Atom| -> Result<AtomIndex, core::convert::Infallible> {
                Ok(crate::atom_registry::intern_atom(&atom))
            },
            TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([0])).unwrap(),
        )
        .unwrap()
    };
    // The third ordinary record grows the exhausted directory to four
    // slots and backs its remaining slot with typed record space.
    for _ in 0..3 {
        let commit = owner
            .install_prepared_term_build(
                &domain.lease,
                roots.clone().into_boxed_slice(),
                RegionSetFragmentInstallVHeapBase::default(),
                make_plan(false),
            )
            .unwrap();
        if let Some(rewritten) = commit.rewritten_existing_roots {
            roots = rewritten.into_vec();
        }
        roots.push(commit.exported_root);
    }
    let before = owner_projection_state(&owner);
    assert_eq!(before.descriptor.cold_len, 3);
    assert_eq!(before.descriptor.cold_capacity, 4);
    let original_roots = roots.clone();
    let commit = owner
        .install_prepared_term_build(
            &domain.lease,
            roots.into_boxed_slice(),
            RegionSetFragmentInstallVHeapBase::default(),
            make_plan(true),
        )
        .unwrap();
    let after = owner_projection_state(&owner);
    assert_eq!(after.base_address, before.base_address);
    assert_eq!(after.requested_bytes, before.requested_bytes);
    assert!(commit.rewritten_existing_roots.is_none());
    assert_eq!(after.descriptor.cold_len, 4);
    let DecodedExecutionWord::External(reference) = commit.exported_root.decode().unwrap() else {
        panic!("a native record retains its cold descriptor");
    };
    let descriptor = owner
        .descriptor_reference(NonZeroU32::new(reference.owner_slot()).unwrap())
        .unwrap();
    let ResidentDescriptorView::NativeRecord(record) =
        owner.project_descriptor(descriptor).unwrap()
    else {
        panic!("the fitting build retains native-record metadata");
    };
    assert_eq!(record.module.atom().as_str(), "record_builder_module");
    assert_eq!(record.name.atom().as_str(), "record_builder_name");
    assert!(record.is_exported);
    assert_eq!(
        record.field_names[0].atom().as_str(),
        "record_builder_field"
    );
    assert_eq!(
        record.field_names[1].atom().as_str(),
        "record_builder_nested"
    );
    assert_eq!(record.children.slots[0], original_roots[0]);
    let nested = record.children.slots[1];
    let mut alias = ExecutionWord::nil();
    owner
        .project_owner_tuple_element_into(nested, 0, &mut alias)
        .unwrap();
    assert_eq!(alias, original_roots[0]);
    for root in original_roots {
        owner.with_owner_term_ref(root, |_| ()).unwrap();
    }
    owner.close();
}

#[test]
fn native_record_field_batch_projection_is_atomic_and_ordered() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _roots| {
        let module = builder.atom(Atom::known("record_projection_module"))?;
        let name = builder.atom(Atom::known("record_projection_name"))?;
        let left = builder.atom(Atom::known("left"))?;
        let right = builder.atom(Atom::known("right"))?;
        let first = builder.small(11)?;
        let second = builder.small(29)?;
        let record =
            builder.native_record(module, name, false, &[(left, first), (right, second)])?;
        builder.select_result(record)
    })
    .unwrap();
    let prepared = plan
        .prepare_same_vm_native_record_term_build(
            crate::PreparedModuleLiteralValueBatch::empty(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
            TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
        )
        .unwrap();
    let commit = owner
        .install_prepared_same_vm_module_literal_term_build(
            &domain.lease,
            Box::new([]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let left = atom_registry::intern_atom(&Atom::known("left"));
    let right = atom_registry::intern_atom(&Atom::known("right"));
    let missing = atom_registry::intern_atom(&Atom::known("missing"));
    let mut outputs = [
        ExecutionWord::small(71).unwrap(),
        ExecutionWord::small(73).unwrap(),
    ];
    assert!(
        owner
            .project_owner_native_record_fields_into(
                commit.exported_root,
                &[right.clone(), left.clone()],
                &mut outputs,
            )
            .unwrap()
    );
    assert_eq!(
        outputs,
        [
            ExecutionWord::small(29).unwrap(),
            ExecutionWord::small(11).unwrap(),
        ]
    );

    let unchanged = [
        ExecutionWord::small(79).unwrap(),
        ExecutionWord::small(83).unwrap(),
    ];
    outputs = unchanged;
    assert!(
        !owner
            .project_owner_native_record_fields_into(
                commit.exported_root,
                &[left.clone(), missing.clone()],
                &mut outputs,
            )
            .unwrap()
    );
    assert_eq!(outputs, unchanged);

    let mut field_output = ExecutionWord::small(89).unwrap();
    assert_eq!(
        owner
            .project_owner_native_record_field_into(
                commit.exported_root,
                &RegionSetNativeRecordFieldIdentity::Local(atom_registry::intern_atom(
                    &Atom::known("record_projection_name"),
                )),
                &left,
                &mut field_output,
            )
            .unwrap(),
        RegionSetNativeRecordFieldProjection::Matched,
    );
    assert_eq!(field_output, ExecutionWord::small(11).unwrap());

    field_output = ExecutionWord::small(97).unwrap();
    assert_eq!(
        owner
            .project_owner_native_record_field_into(
                commit.exported_root,
                &RegionSetNativeRecordFieldIdentity::Any,
                &missing,
                &mut field_output,
            )
            .unwrap(),
        RegionSetNativeRecordFieldProjection::Missing {
            module: atom_registry::intern_atom(&Atom::known("record_projection_module")),
            name: atom_registry::intern_atom(&Atom::known("record_projection_name")),
        },
    );
    assert_eq!(field_output, ExecutionWord::small(97).unwrap());

    assert_eq!(
        owner
            .project_owner_native_record_field_into(
                commit.exported_root,
                &RegionSetNativeRecordFieldIdentity::External {
                    module: atom_registry::intern_atom(&Atom::known("record_projection_module",)),
                    name: atom_registry::intern_atom(&Atom::known("record_projection_name")),
                },
                &right,
                &mut field_output,
            )
            .unwrap(),
        RegionSetNativeRecordFieldProjection::BadRecord,
    );
    assert_eq!(field_output, ExecutionWord::small(97).unwrap());
    owner.close();
}

#[test]
fn native_record_update_copies_metadata_and_applies_final_field_value() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let create = PreparedTermBuildPlan::build(0, |builder, _roots| {
        let module = builder.atom(Atom::known("record_update_module"))?;
        let name = builder.atom(Atom::known("record_update_name"))?;
        let left = builder.atom(Atom::known("left"))?;
        let right = builder.atom(Atom::known("right"))?;
        let first = builder.small(1)?;
        let second = builder.small(2)?;
        let record =
            builder.native_record(module, name, true, &[(left, first), (right, second)])?;
        builder.select_result(record)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let created = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            create,
        )
        .unwrap();
    let source = created.exported_root;
    let roots = Box::new([
        source,
        ExecutionWord::small(17).unwrap(),
        ExecutionWord::small(29).unwrap(),
    ]);
    let update = PreparedTermBuildPlan::build(3, |builder, roots| {
        let source = builder.existing(roots.get(0).unwrap())?;
        let first = builder.existing(roots.get(1).unwrap())?;
        let final_value = builder.existing(roots.get(2).unwrap())?;
        let record = builder.native_record_update(
            source,
            Atom::known("record_update_module"),
            Atom::known("record_update_name"),
            true,
            2,
            &[(0, first), (0, final_value)],
        )?;
        builder.select_result(record)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        TermBuildRootMap::from_complete_inventory_ordinals(3, Box::new([0, 1, 2])).unwrap(),
    )
    .unwrap();
    let commit = owner
        .install_prepared_term_build(
            &domain.lease,
            roots,
            RegionSetFragmentInstallVHeapBase::default(),
            update,
        )
        .unwrap();
    owner
        .with_owner_term_ref(commit.exported_root, |record| {
            record
                .with_native_record(|record| {
                    assert_eq!(record.module().as_str(), "record_update_module");
                    assert_eq!(record.name().as_str(), "record_update_name");
                    assert!(record.is_exported());
                    assert_eq!(record.field_count(), 2);
                    assert_eq!(record.field_name(0).map(Atom::as_str), Some("left"));
                    assert_eq!(record.field_name(1).map(Atom::as_str), Some("right"));
                    assert_eq!(record.field_name(2), None);
                    assert_eq!(record.field_index(&Atom::known("left")), Some(0));
                    assert_eq!(record.field_index(&Atom::known("right")), Some(1));
                })
                .unwrap()
                .unwrap();
        })
        .unwrap();
    let DecodedExecutionWord::External(reference) = commit.exported_root.decode().unwrap() else {
        panic!("a native-record update publishes one cold descriptor");
    };
    let descriptor = owner
        .descriptor_reference(NonZeroU32::new(reference.owner_slot()).unwrap())
        .unwrap();
    let ResidentDescriptorView::NativeRecord(record) =
        owner.project_descriptor(descriptor).unwrap()
    else {
        panic!("the updated descriptor retains native-record kind");
    };
    assert_eq!(
        record.children.slots.as_ref(),
        [
            ExecutionWord::small(29).unwrap(),
            ExecutionWord::small(2).unwrap()
        ]
    );
    let rewritten = commit.rewritten_existing_roots.unwrap();
    let DecodedExecutionWord::External(reference) = rewritten[0].decode().unwrap() else {
        panic!("the source remains a native-record descriptor");
    };
    let descriptor = owner
        .descriptor_reference(NonZeroU32::new(reference.owner_slot()).unwrap())
        .unwrap();
    let ResidentDescriptorView::NativeRecord(record) =
        owner.project_descriptor(descriptor).unwrap()
    else {
        panic!("the source retains native-record kind");
    };
    assert_eq!(
        record.children.slots.as_ref(),
        [
            ExecutionWord::small(1).unwrap(),
            ExecutionWord::small(2).unwrap()
        ]
    );
    owner.close();
}

#[test]
fn fused_module_literal_build_supports_zero_and_one_role_with_root_relocation() {
    let domain = Domain::new();
    let mut empty = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let zero = module_literal_enclosing_tuple_plan(0)
        .prepare_same_vm_module_literal_term_build(
            crate::PreparedModuleLiteralValueBatch::empty(),
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        )
        .unwrap();
    let zero_commit = empty
        .install_prepared_same_vm_module_literal_term_build(
            &domain.lease,
            Box::new([]),
            zero,
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 7,
                old_binary_words: 11,
            },
        )
        .unwrap();
    assert_eq!(zero_commit.rewritten_existing_roots.len(), 0);
    assert_eq!(zero_commit.report.exported_roots, 0);
    assert_eq!(zero_commit.report.replacement_young_binary_words, 7);
    assert_eq!(zero_commit.report.replacement_old_binary_words, 11);
    empty
        .with_owner_term_ref(zero_commit.exported_root, |result| {
            assert_eq!(result.tuple_arity().unwrap(), Some(1));
            result
                .with_tuple_element(0, |tag| assert_eq!(tag.as_small(), Some(83)))
                .unwrap()
                .unwrap();
        })
        .unwrap();
    empty.close();

    let literal = EtfTerm::Tuple(vec![EtfTerm::SmallInteger(29)]);
    let cohort = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&literal)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let mut owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let stale = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let one = module_literal_enclosing_tuple_plan(1)
        .prepare_same_vm_module_literal_term_build(
            prepare_module_literal_batch(&cohort, &[0], &domain.lease),
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        )
        .unwrap();
    let one_commit = owner
        .install_prepared_same_vm_module_literal_term_build(
            &domain.lease,
            Box::new([stale]),
            one,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    assert_eq!(one_commit.report.exported_roots, 1);
    assert_eq!(one_commit.report.imported_allocation_words, 0);
    assert_eq!(one_commit.rewritten_existing_roots.len(), 1);
    let identity = owner.root_scan_identity(&domain.lease).unwrap();
    assert!(owner.shallow_validate_root_word(&identity, stale).is_err());
    owner
        .shallow_validate_root_word(&identity, one_commit.rewritten_existing_roots[0])
        .unwrap();
    owner
        .with_owner_term_ref(one_commit.exported_root, |result| {
            assert_eq!(result.tuple_arity().unwrap(), Some(2));
            result
                .with_tuple_element(0, |imported| {
                    assert_eq!(imported.tuple_arity().unwrap(), Some(1));
                    imported
                        .with_tuple_element(0, |value| {
                            assert_eq!(value.as_small(), Some(29));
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

#[test]
fn projected_tuple_fields_preserve_order_aliases_and_single_projection() {
    struct Field<'build> {
        built: BuiltTerm<'build>,
        ordinal: usize,
    }
    for count in [0, 1, 32, 1024] {
        let mut builder = TermBuilder::new(0);
        let originals = [builder.small(17).unwrap(), builder.small(29).unwrap()];
        let fields = (0..count)
            .map(|ordinal| Field {
                built: originals[ordinal % originals.len()],
                ordinal,
            })
            .collect::<Vec<_>>();
        let projected = std::cell::Cell::new(0);
        let tuple = builder
            .tuple_projected(&fields, |field| {
                assert_eq!(field.ordinal, projected.get());
                projected.set(projected.get() + 1);
                field.built
            })
            .unwrap();
        assert_eq!(projected.get(), count);
        assert_eq!(builder.nodes.len(), 1);
        let TermBuildValue::Node(node) = &builder.values[tuple.value] else {
            panic!("projected tuple retains the ordinary node recipe");
        };
        let TermBuildNode::Tuple { fields: stored } = &builder.nodes[*node] else {
            panic!("tuple node");
        };
        assert_eq!(
            stored.as_ref(),
            fields
                .iter()
                .map(|field| field.built.value)
                .collect::<Vec<_>>()
                .as_slice()
        );
    }
}

#[test]
fn projected_map_checks_fixed_keys_before_values_and_preserves_refusal_order() {
    struct Value<'build> {
        built: BuiltTerm<'build>,
        ordinal: usize,
    }
    for count in [0, 1, 32, 1024] {
        let mut builder = TermBuilder::new(0);
        let original = builder.small(17).unwrap();
        let pairs = (0..count)
            .map(|ordinal| {
                (
                    Atom::from_utf8(format!("projected_key_{ordinal:04}").as_bytes()).unwrap(),
                    Value {
                        built: original,
                        ordinal,
                    },
                )
            })
            .collect::<Vec<_>>();
        let projected = std::cell::Cell::new(0);
        let map = builder
            .ordered_atom_map_projected(&pairs, |value| {
                assert_eq!(value.ordinal, projected.get());
                projected.set(projected.get() + 1);
                value.built
            })
            .unwrap();
        assert_eq!(projected.get(), count);
        assert_eq!(builder.nodes.len(), 1);
        let TermBuildValue::Node(node) = &builder.values[map.value] else {
            panic!("projected map retains the ordinary node recipe");
        };
        let TermBuildNode::FlatMap {
            pair_count,
            children,
        } = &builder.nodes[*node]
        else {
            panic!("flat-map node");
        };
        assert_eq!(*pair_count, count);
        assert_eq!(children.len(), count * 2);
        for (pair, stored) in pairs.iter().zip(children.chunks_exact(2)) {
            let TermBuildValue::Atom(key) = &builder.values[stored[0]] else {
                panic!("original fixed atom key");
            };
            assert_eq!(key, &pair.0);
            assert_eq!(stored[1], original.value);
        }
    }

    for keys in [["b", "b"], ["b", "a"]] {
        let mut builder = TermBuilder::new(0);
        let original = builder.small(17).unwrap();
        let before = (builder.values.len(), builder.nodes.len());
        let pairs = keys.map(|key| {
            (
                Atom::known(key),
                Value {
                    built: original,
                    ordinal: 0,
                },
            )
        });
        let projected = std::cell::Cell::new(0);
        let rejection = builder
            .ordered_atom_map_projected(&pairs, |value| {
                projected.set(projected.get() + 1);
                value.built
            })
            .err()
            .expect("noncanonical keys must refuse");
        assert_eq!(rejection, RegionSetTermBuildRejection::FlatMapKeyOrder);
        assert_eq!(projected.get(), 0);
        assert_eq!((builder.values.len(), builder.nodes.len()), before);
    }

    // Malformed private ordinals exercise handle validation, without
    // fabricating a VM root or claiming allocator-fault coverage.
    let mut builder = TermBuilder::new(0);
    let original = builder.small(17).unwrap();
    let mut invalid = original;
    invalid.value = usize::MAX;
    assert_eq!(
        builder
            .tuple_projected(&[original, invalid], |value| *value)
            .err()
            .expect("invalid field must refuse"),
        RegionSetTermBuildRejection::InvalidBuiltTerm
    );
    assert_eq!(builder.values.len(), 1);
    assert!(builder.nodes.is_empty());
    let pairs = [(Atom::known("a"), original), (Atom::known("b"), invalid)];
    let projected = std::cell::Cell::new(0);
    assert_eq!(
        builder
            .ordered_atom_map_projected(&pairs, |value| {
                projected.set(projected.get() + 1);
                *value
            })
            .err()
            .expect("invalid map value must refuse"),
        RegionSetTermBuildRejection::InvalidBuiltTerm
    );
    assert_eq!(projected.get(), 2);
    assert_eq!(
        builder.values.len(),
        2,
        "first valid key is staged before second value refuses"
    );
    assert!(matches!(&builder.values[1], TermBuildValue::Atom(key) if key == &pairs[0].0));
    assert!(
        builder.nodes.is_empty(),
        "no map node publishes after value refusal"
    );
}

#[test]
fn native_ordered_atom_map_equals_its_detached_import_in_registry_order() {
    let domain = Domain::new();
    let low_name = Atom::known("native_ordered_map_regression_a");
    let high_name = Atom::known("native_ordered_map_regression_z");
    let high = atom_registry::intern_atom(&high_name);
    let low = atom_registry::intern_atom(&low_name);
    assert!(
        high.index() < low.index(),
        "registry order deliberately opposes lexical order"
    );
    let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let low_value = builder.small(11)?;
        let high_value = builder.small(29)?;
        let map = builder.ordered_atom_map(&[
            (low_name.clone(), low_value),
            (high_name.clone(), high_value),
        ])?;
        builder.select_result(map)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let commit = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap();
    let detached = owner
        .detach_term(&domain.lease, commit.exported_root)
        .unwrap();
    let imported = owner
        .install_detached_term(
            &domain.lease,
            Box::new([commit.exported_root]),
            detached,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let original = imported.rewritten_existing_roots.as_ref().unwrap()[0];
    owner
        .with_owner_term_ref(original, |left| {
            owner
                .with_owner_term_ref(imported.exported_root, |right| {
                    assert!(left.exact_equal(&right).unwrap());
                    assert!(left.equivalent_equal(&right).unwrap());
                })
                .unwrap();
        })
        .unwrap();
    for root in [original, imported.exported_root] {
        let DecodedExecutionWord::External(reference) = root.decode().unwrap() else {
            panic!("native maps remain resident descriptors");
        };
        let descriptor = owner
            .descriptor_reference(NonZeroU32::new(reference.owner_slot()).unwrap())
            .unwrap();
        let ResidentDescriptorView::FlatMap(map) = owner.project_descriptor(descriptor).unwrap()
        else {
            panic!("small native maps use the selected flat descriptor");
        };
        assert_eq!(
            map.children.slots[0].decode().unwrap(),
            DecodedExecutionWord::Atom(high.index())
        );
        assert_eq!(
            map.children.slots[1].decode().unwrap(),
            DecodedExecutionWord::Small(29)
        );
        assert_eq!(
            map.children.slots[2].decode().unwrap(),
            DecodedExecutionWord::Atom(low.index())
        );
        assert_eq!(
            map.children.slots[3].decode().unwrap(),
            DecodedExecutionWord::Small(11)
        );
    }
    owner.close();
}

#[test]
fn fused_ordered_atom_map_retains_imported_value_and_canonical_key_order() {
    let domain = Domain::new();
    let literal = EtfTerm::Tuple(vec![EtfTerm::SmallInteger(29)]);
    let cohort = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&literal)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let prepared = PreparedTermBuildPlan::build(1, |builder, roots| {
        let addr = builder.existing(roots.get(0).unwrap())?;
        let family = builder.atom(Atom::known("inet"))?;
        let map = builder
            .ordered_atom_map(&[(Atom::known("addr"), addr), (Atom::known("family"), family)])?;
        builder.select_result(map)
    })
    .unwrap()
    .prepare_same_vm_module_literal_term_build(
        prepare_module_literal_batch(&cohort, &[0], &domain.lease),
        |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
    )
    .unwrap();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let commit = owner
        .install_prepared_same_vm_module_literal_term_build(
            &domain.lease,
            Box::new([]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let DecodedExecutionWord::External(reference) = commit.exported_root.decode().unwrap() else {
        panic!("the fused map build publishes one flat-map descriptor");
    };
    let descriptor = owner
        .descriptor_reference(NonZeroU32::new(reference.owner_slot()).unwrap())
        .unwrap();
    let ResidentDescriptorView::FlatMap(map) = owner.project_descriptor(descriptor).unwrap() else {
        panic!("the fused map build uses the resident flat-map authority");
    };
    assert_eq!(map.pair_count, 2);
    assert_eq!(map.order, FlatMapPhysicalOrder::CanonicalAtBuild);
    for (index, name) in ["addr", "family"].into_iter().enumerate() {
        assert_eq!(
            map.children.slots[index * 2].decode().unwrap(),
            DecodedExecutionWord::Atom(atom_registry::intern_atom(&Atom::known(name)).index())
        );
    }
    owner
        .with_owner_term_ref(map.children.slots[1], |addr| {
            assert_eq!(addr.tuple_arity().unwrap(), Some(1));
            addr.with_tuple_element(0, |value| {
                assert_eq!(value.as_small(), Some(29));
            })
            .unwrap()
            .unwrap();
        })
        .unwrap();
    owner.close();
}

#[test]
fn fused_module_literal_build_preserves_alias_and_distinct_image_loci() {
    let domain = Domain::new();
    let equal = EtfTerm::Tuple(vec![EtfTerm::SmallInteger(41)]);
    let cohort = domain
        .lease
        .activate_module_literal_image(
            &[
                ModuleLiteralInput::etf(&equal),
                ModuleLiteralInput::etf(&equal),
            ],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let alias = module_literal_enclosing_tuple_plan(2)
        .prepare_same_vm_module_literal_term_build(
            prepare_module_literal_batch(&cohort, &[0, 0], &domain.lease),
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        )
        .unwrap();
    let mut alias_owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let alias_commit = alias_owner
        .install_prepared_same_vm_module_literal_term_build(
            &domain.lease,
            Box::new([]),
            alias,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let mut alias_left = ExecutionWord::nil();
    let mut alias_right = ExecutionWord::nil();
    assert!(
        alias_owner
            .project_owner_tuple_element_into(alias_commit.exported_root, 0, &mut alias_left,)
            .unwrap()
    );
    assert!(
        alias_owner
            .project_owner_tuple_element_into(alias_commit.exported_root, 1, &mut alias_right,)
            .unwrap()
    );
    assert_eq!(alias_left, alias_right);
    alias_owner.close();

    let distinct = module_literal_enclosing_tuple_plan(2)
        .prepare_same_vm_module_literal_term_build(
            prepare_module_literal_batch(&cohort, &[0, 1], &domain.lease),
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        )
        .unwrap();
    let mut distinct_owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let distinct_commit = distinct_owner
        .install_prepared_same_vm_module_literal_term_build(
            &domain.lease,
            Box::new([]),
            distinct,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let mut distinct_left = ExecutionWord::nil();
    let mut distinct_right = ExecutionWord::nil();
    assert!(
        distinct_owner
            .project_owner_tuple_element_into(distinct_commit.exported_root, 0, &mut distinct_left,)
            .unwrap()
    );
    assert!(
            distinct_owner
                .project_owner_tuple_element_into(
                    distinct_commit.exported_root,
                    1,
                    &mut distinct_right,
                )
                .unwrap()
        );
    assert_ne!(distinct_left, distinct_right);
    distinct_owner
        .with_owner_term_ref_pair(distinct_left, distinct_right, |left, right| {
            assert!(left.exact_equal(&right).unwrap());
        })
        .unwrap();
    distinct_owner.close();
}

#[test]
fn fused_module_literal_build_rejects_foreign_vm_and_excess_roles() {
    let source = Domain::new();
    let literal = EtfTerm::Tuple(vec![EtfTerm::SmallInteger(47)]);
    let cohort = source
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&literal)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let destination = Domain::new();
    let foreign = cohort
        .select_role(&cohort.roles()[0])
        .expect("the role belongs to its activated cohort");
    let rejection = match crate::ActivatedModuleLiteralSelection::
            prepare_same_vm_process_module_literal_batch_import(
                vec![foreign],
                &destination.lease,
            )
        {
            Ok(_) => panic!("a foreign module literal must not prepare"),
            Err(rejection) => rejection,
        };
    assert!(matches!(
        rejection,
        ModuleLiteralValueBatchPreparationRejection::SourceVmMismatch
    ));

    let inline_cohort = destination
        .lease
        .activate_module_literal_image(
            &[
                ModuleLiteralInput::etf(&EtfTerm::SmallInteger(1)),
                ModuleLiteralInput::etf(&EtfTerm::SmallInteger(2)),
                ModuleLiteralInput::etf(&EtfTerm::SmallInteger(3)),
            ],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let rejection = match module_literal_enclosing_tuple_plan(3)
        .prepare_same_vm_module_literal_term_build(
            prepare_module_literal_batch(&inline_cohort, &[0, 1, 2], &destination.lease),
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        ) {
        Ok(_) => panic!("three module-literal roles must not prepare"),
        Err(rejection) => rejection,
    };
    assert!(matches!(
        rejection,
        ModuleLiteralTermBuildPreparationRejection::LiteralRoleArity {
            maximum: 2,
            observed: 3,
        }
    ));
}

#[test]
fn fused_module_literal_build_faults_preserve_owner_roots_and_source() {
    for fault in [
        OwnedTermImportBatchFaultPoint::BeforeOutputScratch,
        OwnedTermImportBatchFaultPoint::BeforeSourceTransitScratch,
        OwnedTermImportBatchFaultPoint::BeforeSourceAdmission(1),
        OwnedTermImportBatchFaultPoint::AfterSourcePlan(1),
        OwnedTermImportBatchFaultPoint::AfterCumulativeLayout,
        OwnedTermImportBatchFaultPoint::Copy(FragmentHeapCopyFaultPoint::AfterCandidateValidation),
        OwnedTermImportBatchFaultPoint::Copy(FragmentHeapCopyFaultPoint::BeforeSwap),
    ] {
        let domain = Domain::new();
        let literal = EtfTerm::Tuple(vec![EtfTerm::SmallInteger(53)]);
        let cohort = domain
            .lease
            .activate_module_literal_image(
                &[ModuleLiteralInput::etf(&literal)],
                module_literal_activation_identity(),
                |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
            )
            .unwrap();
        let expected_pid = domain.vm.mint_pid(101, 3).unwrap();
        let expected_ref = domain.vm.mint_ref_words(&[103, 107]).unwrap();
        let expected_port = domain.vm.mint_port((1_u64 << 60) - 1).unwrap();
        let (expected_resource, close_calls, drops) = resource_fixture(None);
        let resource_survivor = expected_resource.clone();
        let prepared = module_literal_identity_enclosing_tuple_plan(
            expected_pid.clone(),
            expected_ref.clone(),
            expected_port.clone(),
            expected_resource,
        )
        .prepare_same_vm_module_literal_term_build(
            prepare_module_literal_batch(&cohort, &[0], &domain.lease),
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        )
        .unwrap();
        let mut owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
        let existing = owner
            .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
            .unwrap();
        let before = owner_projection_state(&owner);
        let failure = owner
            .install_prepared_same_vm_module_literal_term_build_with_fault(
                &domain.lease,
                Box::new([existing]),
                prepared,
                RegionSetFragmentInstallVHeapBase {
                    young_binary_words: 13,
                    old_binary_words: 17,
                },
                fault,
            )
            .unwrap_err();
        assert!(!failure.retirement_incident);
        assert_eq!(owner_projection_state(&owner), before);
        let identity = owner.root_scan_identity(&domain.lease).unwrap();
        owner
            .shallow_validate_root_word(&identity, existing)
            .unwrap();

        let survivor = module_literal_identity_enclosing_tuple_plan(
            expected_pid.clone(),
            expected_ref.clone(),
            expected_port.clone(),
            resource_survivor.clone(),
        )
        .prepare_same_vm_module_literal_term_build(
            prepare_module_literal_batch(&cohort, &[0], &domain.lease),
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        )
        .unwrap();
        let committed = owner
            .install_prepared_same_vm_module_literal_term_build(
                &domain.lease,
                Box::new([existing]),
                survivor,
                RegionSetFragmentInstallVHeapBase {
                    young_binary_words: 13,
                    old_binary_words: 17,
                },
            )
            .unwrap();
        assert_eq!(committed.report.replacement_young_binary_words, 13);
        assert_eq!(committed.report.replacement_old_binary_words, 17);
        let mut imported_pid = ExecutionWord::nil();
        assert!(
            owner
                .project_owner_tuple_element_into(committed.exported_root, 1, &mut imported_pid,)
                .unwrap()
        );
        assert_resident_pid(&owner, imported_pid, &expected_pid);
        let mut imported_ref = ExecutionWord::nil();
        let mut imported_port = ExecutionWord::nil();
        let mut imported_resource = ExecutionWord::nil();
        owner
            .project_owner_tuple_element_into(committed.exported_root, 2, &mut imported_ref)
            .unwrap();
        owner
            .project_owner_tuple_element_into(committed.exported_root, 3, &mut imported_port)
            .unwrap();
        owner
            .project_owner_tuple_element_into(committed.exported_root, 4, &mut imported_resource)
            .unwrap();
        assert_resident_ref(&owner, imported_ref, &expected_ref);
        assert_resident_port(&owner, imported_port, &expected_port);
        assert_resident_resource(&owner, imported_resource, &resource_survivor);
        assert_eq!(close_calls.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        owner.close();
        assert_eq!(close_calls.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        drop(resource_survivor);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn fitting_imported_term_build_preserves_owner_and_compound_aliases() {
    use core::convert::Infallible;
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let value = fragments
        .sealed_tuple(&[41])
        .0
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let prepared = PreparedTermBuildPlan::build(2, |builder, roots| {
        let first = builder.existing(roots.get(0).unwrap())?;
        let alias = builder.existing(roots.get(1).unwrap())?;
        let tuple = builder.tuple(&[first, alias])?;
        builder.select_result(tuple)
    })
    .unwrap()
    .prepare_same_vm_owned_term_term_build(vec![value.clone(), value], |atom| {
        Ok::<_, Infallible>(atom_registry::intern_atom(&atom))
    })
    .unwrap();
    let mut owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let retained = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let grown = owner
        .grow_stopped_inner(
            Some(&domain.lease),
            Box::new([retained]),
            B5Growth {
                young_capacity: 128,
                old_capacity: 128,
                cold_capacity: 16,
            },
            RelocationFaultSelector::default(),
        )
        .unwrap_or_else(|failure| panic!("import reserve: {:?}", failure.rejection));
    owner = grown.owner;
    let retained = grown.roots[0];
    let before = owner_projection_state(&owner);
    let commit = owner
        .install_prepared_same_vm_owned_term_term_build(
            &domain.lease,
            Box::new([retained]),
            prepared,
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 11,
                old_binary_words: 13,
            },
        )
        .unwrap();
    assert_eq!(
        owner_projection_state(&owner).base_address,
        before.base_address
    );
    assert_eq!(commit.rewritten_existing_roots.as_ref(), &[retained]);
    assert_eq!(commit.report.imported_young_binary_words, 0);
    assert_eq!(commit.report.replacement_young_binary_words, 11);
    assert_eq!(commit.report.replacement_old_binary_words, 13);
    let mut first = ExecutionWord::nil();
    let mut alias = ExecutionWord::nil();
    assert!(
        owner
            .project_owner_tuple_element_into(commit.exported_root, 0, &mut first)
            .unwrap()
    );
    assert!(
        owner
            .project_owner_tuple_element_into(commit.exported_root, 1, &mut alias)
            .unwrap()
    );
    assert_eq!(first, alias);
    owner
        .with_owner_term_ref(first, |term| {
            assert_eq!(term.tuple_arity().unwrap(), Some(1));
            term.with_tuple_element(0, |field| assert_eq!(field.as_small(), Some(41)))
                .unwrap()
                .unwrap();
        })
        .unwrap();
    owner.close();
}

#[test]
fn fitting_imported_flat_map_pid_and_resource_share_one_record_tail() {
    use core::convert::Infallible;

    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let (fragment, _probe) = fragments.sealed_flat_map(&[(11, 17)]);
    let imported = fragment
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let pid = domain.vm.mint_pid(131, 17).unwrap();
    let (resource, close_calls, drops) = resource_fixture(None);
    let resource_survivor = resource.clone();
    let build_plan = |imported: crate::OwnedTerm, resource: ResourceRef| {
        PreparedTermBuildPlan::build(1, |builder, roots| {
            let imported = builder.existing(roots.get(0).unwrap())?;
            let key = builder.atom(Atom::known("owner"))?;
            let map = builder.singleton_map(key, imported)?;
            let pid = builder.pid(pid.clone())?;
            let resource = builder.resource(resource)?;
            let result = builder.tuple(&[map, pid, resource])?;
            builder.select_result(result)
        })
        .unwrap()
        .prepare_same_vm_owned_term_term_build(vec![imported], |atom| {
            Ok::<_, Infallible>(atom_registry::intern_atom(&atom))
        })
        .unwrap()
    };
    let reserve_owner = || {
        let owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
        let retained = owner
            .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
            .unwrap();
        let grown = owner
            .grow_stopped_inner(
                Some(&domain.lease),
                Box::new([retained]),
                B5Growth {
                    young_capacity: 128,
                    old_capacity: 128,
                    cold_capacity: 16,
                },
                RelocationFaultSelector::default(),
            )
            .unwrap_or_else(|failure| panic!("import reserve: {:?}", failure.rejection));
        (grown.owner, grown.roots[0])
    };
    let prepared = build_plan(imported, resource);
    let (mut owner, retained) = reserve_owner();
    let before = owner_projection_state(&owner);
    let commit = owner
        .install_prepared_same_vm_owned_term_term_build(
            &domain.lease,
            Box::new([retained]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let after = owner_projection_state(&owner);
    assert_eq!(after.base_address, before.base_address);
    assert_eq!(after.descriptor.young_len, before.descriptor.young_len + 4);
    assert_eq!(after.descriptor.cold_len, before.descriptor.cold_len + 4);
    assert_eq!(commit.rewritten_existing_roots.as_ref(), &[retained]);
    let identity = owner.root_scan_identity(&domain.lease).unwrap();
    owner
        .shallow_validate_root_word(&identity, retained)
        .unwrap();

    let first_new_slot = before.descriptor.cold_len + 1;
    let kinds: Vec<_> = (first_new_slot..=first_new_slot + 3)
        .map(|slot| {
            owner
                .descriptor_reference(NonZeroU32::new(slot as u32).unwrap())
                .unwrap()
                .kind
        })
        .collect();
    assert_eq!(
        kinds,
        [
            DescriptorRecordKind::ResidentFlatMap,
            DescriptorRecordKind::ResidentFlatMap,
            DescriptorRecordKind::ResidentPid,
            DescriptorRecordKind::ResidentResource,
        ]
    );

    let mut generated_map = ExecutionWord::nil();
    let mut built_pid = ExecutionWord::nil();
    let mut built_resource = ExecutionWord::nil();
    for (index, output) in [&mut generated_map, &mut built_pid, &mut built_resource]
        .into_iter()
        .enumerate()
    {
        assert!(
            owner
                .project_owner_tuple_element_into(commit.exported_root, index, output)
                .unwrap()
        );
    }
    owner
        .with_owner_term_ref(generated_map, |term| {
            assert_eq!(term.class().unwrap(), LexicalTermClass::Map { pairs: 1 });
            assert_eq!(
                term.bounded_map_pairs(2, 2).unwrap(),
                RegionSetBoundedMapProjection::Pairs(vec![(
                    crate::LexicalBoundedMapField::Atom(Atom::known("owner")),
                    crate::LexicalBoundedMapField::Other,
                )])
            );
        })
        .unwrap();
    assert_resident_pid(&owner, built_pid, &pid);
    assert_resident_resource(&owner, built_resource, &resource_survivor);
    assert_eq!(close_calls.load(Ordering::SeqCst), 0);
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    owner.close();
    assert_eq!(close_calls.load(Ordering::SeqCst), 0);
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    drop(resource_survivor);
    assert_eq!(drops.load(Ordering::SeqCst), 1);

    let panic_payload_drops = Arc::new(AtomicUsize::new(0));
    let (resource, close_calls, drops) = resource_fixture(Some(Arc::clone(&panic_payload_drops)));
    let (fragment, _probe) = fragments.sealed_flat_map(&[(19, 23)]);
    let imported = fragment
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let prepared = build_plan(imported, resource);
    let (mut owner, retained) = reserve_owner();
    let before = owner_projection_state(&owner);
    reset_test_lifecycle();
    // BeforeSwap rejects the prepared replacement candidate. Candidate
    // retirement contains the resource destructor panic while preserving
    // the live source owner and its retained root.
    let failure = owner
        .install_prepared_same_vm_owned_term_term_build_with_fault(
            &domain.lease,
            Box::new([retained]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
            OwnedTermImportBatchFaultPoint::Copy(FragmentHeapCopyFaultPoint::BeforeSwap),
        )
        .unwrap_err();
    assert_eq!(
        failure.rejection,
        RegionSetFragmentInstallRejection::PreparationPanicked
    );
    assert_eq!(owner_projection_state(&owner), before);
    let identity = owner.root_scan_identity(&domain.lease).unwrap();
    owner
        .shallow_validate_root_word(&identity, retained)
        .unwrap();
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    assert_eq!(panic_payload_drops.load(Ordering::SeqCst), 0);
    assert_eq!(close_calls.load(Ordering::SeqCst), 0);
    owner.close();
}

#[test]
fn fused_owned_term_build_supports_zero_one_and_multi_compound_root_envelopes() {
    use core::convert::Infallible;

    let domain = Domain::new();
    let sender = domain.vm.mint_pid(107, 5).unwrap();
    let inline = owned_term_exit_envelope_plan(3, sender.clone())
        .prepare_same_vm_owned_term_term_build(
            vec![
                OwnedTerm::portable_atom(Atom::known("normal")),
                OwnedTerm::portable_small(17).unwrap(),
                OwnedTerm::portable_nil(),
            ],
            |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let mut inline_owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let inline_commit = inline_owner
        .install_prepared_same_vm_owned_term_term_build(
            &domain.lease,
            Box::new([]),
            inline,
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 11,
                old_binary_words: 13,
            },
        )
        .unwrap();
    assert_eq!(inline_commit.report.exported_roots, 0);
    assert_eq!(inline_commit.report.imported_young_binary_words, 0);
    assert_eq!(inline_commit.report.replacement_young_binary_words, 11);
    assert_eq!(inline_commit.report.replacement_old_binary_words, 13);
    inline_owner
        .with_owner_term_ref(inline_commit.exported_root, |envelope| {
            assert_eq!(envelope.tuple_arity().unwrap(), Some(5));
            envelope
                .with_tuple_element(2, |reason| {
                    assert_eq!(reason.as_atom().unwrap().unwrap().as_str(), "normal");
                })
                .unwrap()
                .unwrap();
            envelope
                .with_tuple_element(3, |small| assert_eq!(small.as_small(), Some(17)))
                .unwrap()
                .unwrap();
            envelope
                .with_tuple_element(4, |nil| assert!(nil.is_nil()))
                .unwrap()
                .unwrap();
        })
        .unwrap();
    inline_owner.close();

    let fragments = HamtFragmentDomain::new(&domain.vm);
    let one = fragments
        .sealed_tuple(&[41])
        .0
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let one = owned_term_exit_envelope_plan(1, sender.clone())
        .prepare_same_vm_owned_term_term_build(vec![one], |atom| {
            Ok::<_, Infallible>(atom_registry::intern_atom(&atom))
        })
        .unwrap();
    let mut one_owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let one_commit = one_owner
        .install_prepared_same_vm_owned_term_term_build(
            &domain.lease,
            Box::new([]),
            one,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    assert_eq!(one_commit.report.exported_roots, 1);
    one_owner.close();

    let first = fragments
        .sealed_tuple(&[61])
        .0
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let first_alias = first.clone();
    let second = fragments
        .sealed_tuple(&[67])
        .0
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let lifecycle_before = fragments.fragment_domain.lifecycle_snapshot();
    let prepared = owned_term_exit_envelope_plan(4, sender.clone())
        .prepare_same_vm_owned_term_term_build(
            vec![
                OwnedTerm::portable_atom(Atom::known("normal")),
                first,
                first_alias,
                second,
            ],
            |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let mut owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let stale = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let commit = owner
        .install_prepared_same_vm_owned_term_term_build(
            &domain.lease,
            Box::new([stale]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    assert_eq!(commit.report.exported_roots, 3);
    assert_eq!(
        fragments.fragment_domain.lifecycle_snapshot().retirements,
        lifecycle_before.retirements + 2,
        "the final source owners retire after the enclosing result publishes"
    );
    let rewritten = commit.rewritten_existing_roots[0];
    let identity = owner.root_scan_identity(&domain.lease).unwrap();
    owner
        .shallow_validate_root_word(&identity, rewritten)
        .unwrap();
    assert!(owner.shallow_validate_root_word(&identity, stale).is_err());
    let mut pid_root = ExecutionWord::nil();
    let mut first_root = ExecutionWord::nil();
    let mut alias_root = ExecutionWord::nil();
    let mut second_root = ExecutionWord::nil();
    for (index, output) in [
        (1, &mut pid_root),
        (3, &mut first_root),
        (4, &mut alias_root),
        (5, &mut second_root),
    ] {
        assert!(
            owner
                .project_owner_tuple_element_into(commit.exported_root, index, output)
                .unwrap()
        );
    }
    assert_resident_pid(&owner, pid_root, &sender);
    assert_eq!(first_root, alias_root);
    owner
        .with_owner_term_ref_pair(first_root, second_root, |first, second| {
            assert!(!first.exact_equal(&second).unwrap());
        })
        .unwrap();
    owner.close();
}

#[test]
fn fused_owned_identity_build_preserves_external_provenance_and_fault_rollback() {
    use core::convert::Infallible;

    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let node = NodeName::parse("owned-identities@identity.test").unwrap();
    let node_atom = Atom::known(node.as_str());
    let creation = 71;
    let lease = ExternalNodeLease::acquire(node, creation);
    let monitor_ref = Ref::external_with_lease(
        erly_symbols::Ref::new(node_atom.clone(), creation, &[31, 37, 41]).unwrap(),
        lease.clone(),
    );
    let port = Port::external_with_lease(
        erly_symbols::Port::new(node_atom, u64::MAX, creation),
        lease,
    );
    let pid = domain.vm.mint_pid(43, 5).unwrap();
    let (resource, close_calls, drops) = resource_fixture(None);
    let resource_survivor = resource.clone();
    let owned = fragments
        .sealed_tuple(&[47])
        .0
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let alias = owned.clone();
    let prepared =
        owned_term_identity_down_plan(2, monitor_ref.clone(), pid.clone(), port.clone(), resource)
            .prepare_same_vm_owned_term_term_build(vec![owned, alias], |atom| {
                Ok::<_, Infallible>(atom_registry::intern_atom(&atom))
            })
            .unwrap();
    let mut owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let stale = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let commit = owner
        .install_prepared_same_vm_owned_term_term_build(
            &domain.lease,
            Box::new([stale]),
            prepared,
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 79,
                old_binary_words: 83,
            },
        )
        .unwrap();
    assert_eq!(commit.report.replacement_young_binary_words, 79);
    assert_eq!(commit.report.replacement_old_binary_words, 83);
    let identity = owner.root_scan_identity(&domain.lease).unwrap();
    assert!(owner.shallow_validate_root_word(&identity, stale).is_err());
    owner
        .shallow_validate_root_word(&identity, commit.rewritten_existing_roots[0])
        .unwrap();
    let mut down = ExecutionWord::nil();
    let mut alias_ref = ExecutionWord::nil();
    let mut built_port = ExecutionWord::nil();
    let mut built_resource = ExecutionWord::nil();
    let mut imported = ExecutionWord::nil();
    let mut imported_alias = ExecutionWord::nil();
    for (index, output) in [
        &mut down,
        &mut alias_ref,
        &mut built_port,
        &mut built_resource,
        &mut imported,
        &mut imported_alias,
    ]
    .into_iter()
    .enumerate()
    {
        assert!(
            owner
                .project_owner_tuple_element_into(commit.exported_root, index, output)
                .unwrap()
        );
    }
    let mut down_ref = ExecutionWord::nil();
    let mut down_pid = ExecutionWord::nil();
    owner
        .project_owner_tuple_element_into(down, 1, &mut down_ref)
        .unwrap();
    owner
        .project_owner_tuple_element_into(down, 3, &mut down_pid)
        .unwrap();
    assert_eq!(down_ref, alias_ref);
    assert_resident_ref(&owner, down_ref, &monitor_ref);
    assert_resident_pid(&owner, down_pid, &pid);
    assert_resident_port(&owner, built_port, &port);
    assert_resident_resource(&owner, built_resource, &resource_survivor);
    assert_eq!(imported, imported_alias);
    assert_eq!(close_calls.load(Ordering::SeqCst), 0);
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    owner.close();
    assert_eq!(close_calls.load(Ordering::SeqCst), 0);
    assert_eq!(drops.load(Ordering::SeqCst), 0);

    let mut owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let root = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    for fault in [
        OwnedTermImportBatchFaultPoint::BeforeOutputScratch,
        OwnedTermImportBatchFaultPoint::AfterCumulativeLayout,
        OwnedTermImportBatchFaultPoint::Copy(FragmentHeapCopyFaultPoint::AfterCandidateValidation),
        OwnedTermImportBatchFaultPoint::Copy(FragmentHeapCopyFaultPoint::BeforeSwap),
    ] {
        let owned = fragments
            .sealed_tuple(&[53])
            .0
            .into_owned_roots()
            .unwrap()
            .into_terms()
            .next()
            .unwrap();
        let survivor = owned.clone();
        let prepared = owned_term_identity_down_plan(
            1,
            domain.vm.mint_ref_words(&[59]).unwrap(),
            domain.vm.mint_pid(61, 7).unwrap(),
            domain.vm.mint_port(67).unwrap(),
            resource_survivor.clone(),
        )
        .prepare_same_vm_owned_term_term_build(vec![owned], |atom| {
            Ok::<_, Infallible>(atom_registry::intern_atom(&atom))
        })
        .unwrap();
        let before = owner_projection_state(&owner);
        let failure = owner
            .install_prepared_same_vm_owned_term_term_build_with_fault(
                &domain.lease,
                Box::new([root]),
                prepared,
                RegionSetFragmentInstallVHeapBase {
                    young_binary_words: 89,
                    old_binary_words: 97,
                },
                fault,
            )
            .unwrap_err();
        assert!(matches!(
            failure.rejection,
            RegionSetFragmentInstallRejection::AllocationFailure
                | RegionSetFragmentInstallRejection::PreparationPanicked
        ));
        assert_eq!(owner_projection_state(&owner), before);
        let identity = owner.root_scan_identity(&domain.lease).unwrap();
        owner.shallow_validate_root_word(&identity, root).unwrap();
        assert_eq!(close_calls.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        drop(survivor);
    }
    owner.close();
    drop(resource_survivor);
    assert_eq!(close_calls.load(Ordering::SeqCst), 0);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

#[test]
fn fused_owned_term_build_rejects_atom_and_foreign_vm_before_publication() {
    use core::convert::Infallible;

    let domain = Domain::new();
    let sender = domain.vm.mint_pid(109, 7).unwrap();
    let atom_rejection = match owned_term_exit_envelope_plan(1, sender.clone())
        .prepare_same_vm_owned_term_term_build(
            vec![OwnedTerm::portable_atom(Atom::known("normal"))],
            |_| Ok::<_, Infallible>(atom_registry::intern("kill")),
        ) {
        Ok(_) => panic!("a mismatched portable atom must not prepare"),
        Err(rejection) => rejection,
    };
    assert!(matches!(
        atom_rejection,
        OwnedTermTermBuildPreparationRejection::OwnedTerm(
            OwnedTermImportBatchPreparationRejection::AtomIdentityMismatch
        )
    ));

    let foreign = Domain::new();
    let foreign_fragments = HamtFragmentDomain::new(&foreign.vm);
    let owned = foreign_fragments
        .sealed_tuple(&[71])
        .0
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let prepared = owned_term_exit_envelope_plan(1, sender)
        .prepare_same_vm_owned_term_term_build(vec![owned], |atom| {
            Ok::<_, Infallible>(atom_registry::intern_atom(&atom))
        })
        .unwrap();
    let mut owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let root = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let before = owner_projection_state(&owner);
    let failure = owner
        .install_prepared_same_vm_owned_term_term_build(
            &domain.lease,
            Box::new([root]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap_err();
    assert_eq!(
        failure.rejection,
        RegionSetFragmentInstallRejection::SourceVmMismatch
    );
    assert_eq!(owner_projection_state(&owner), before);
    let identity = owner.root_scan_identity(&domain.lease).unwrap();
    owner.shallow_validate_root_word(&identity, root).unwrap();
    owner.close();
}

#[test]
fn fused_owned_term_build_faults_preserve_owner_roots_and_sources() {
    use core::convert::Infallible;

    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let mut owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let root = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let base = RegionSetFragmentInstallVHeapBase {
        young_binary_words: 43,
        old_binary_words: usize::MAX,
    };
    for fault in [
        OwnedTermImportBatchFaultPoint::BeforeOutputScratch,
        OwnedTermImportBatchFaultPoint::BeforeSourceTransitScratch,
        OwnedTermImportBatchFaultPoint::BeforeSourceAdmission(2),
        OwnedTermImportBatchFaultPoint::AfterSourcePlan(1),
        OwnedTermImportBatchFaultPoint::AfterSourcePlan(2),
        OwnedTermImportBatchFaultPoint::AfterCumulativeLayout,
        OwnedTermImportBatchFaultPoint::Copy(FragmentHeapCopyFaultPoint::AfterCandidateValidation),
        OwnedTermImportBatchFaultPoint::Copy(FragmentHeapCopyFaultPoint::BeforeFinalMatch),
        OwnedTermImportBatchFaultPoint::Copy(FragmentHeapCopyFaultPoint::BeforeSwap),
    ] {
        let first = fragments
            .sealed_tuple(&[73])
            .0
            .into_owned_roots()
            .unwrap()
            .into_terms()
            .next()
            .unwrap();
        let second = fragments
            .sealed_tuple(&[79])
            .0
            .into_owned_roots()
            .unwrap()
            .into_terms()
            .next()
            .unwrap();
        let survivors = (first.clone(), second.clone());
        let prepared = owned_term_exit_envelope_plan(2, domain.vm.mint_pid(113, 11).unwrap())
            .prepare_same_vm_owned_term_term_build(vec![first, second], |atom| {
                Ok::<_, Infallible>(atom_registry::intern_atom(&atom))
            })
            .unwrap();
        let owner_before = owner_projection_state(&owner);
        let lifecycle_before = fragments.fragment_domain.lifecycle_snapshot();
        let failure = owner
            .install_prepared_same_vm_owned_term_term_build_with_fault(
                &domain.lease,
                Box::new([root]),
                prepared,
                base,
                fault,
            )
            .unwrap_err();
        assert!(matches!(
            failure.rejection,
            RegionSetFragmentInstallRejection::AllocationFailure
                | RegionSetFragmentInstallRejection::PreparationPanicked
        ));
        assert_eq!(owner_projection_state(&owner), owner_before);
        let identity = owner.root_scan_identity(&domain.lease).unwrap();
        owner.shallow_validate_root_word(&identity, root).unwrap();
        assert_eq!(
            fragments.fragment_domain.lifecycle_snapshot().retirements,
            lifecycle_before.retirements
        );
        drop(survivors);
    }
    owner.close();
}

#[test]
fn recoverable_fused_owned_build_returns_exact_recipe_after_install_fault() {
    use core::convert::Infallible;

    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let source = fragments
        .sealed_tuple(&[83])
        .0
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let identity_plan = PreparedTermBuildPlan::build(1, |builder, roots| {
        let result = builder.existing(roots.get(0).unwrap())?;
        builder.select_result(result)
    })
    .unwrap();
    let roles = vec![source.clone()];
    assert!(identity_plan.can_forward_single_fragment_role(&domain.lease, &roles));
    let foreign = Domain::new();
    assert!(!identity_plan.can_forward_single_fragment_role(&foreign.lease, &roles));
    let constructed = PreparedTermBuildPlan::build(1, |builder, roots| {
        let field = builder.existing(roots.get(0).unwrap())?;
        let result = builder.tuple(&[field])?;
        builder.select_result(result)
    })
    .unwrap();
    assert!(!constructed.can_forward_single_fragment_role(&domain.lease, &roles));
    assert!(roles[0].has_same_retained_root(&source));
    drop((constructed, identity_plan, roles));
    let alias = source.clone();
    let recoverable = owned_term_exit_envelope_plan(2, domain.vm.mint_pid(127, 13).unwrap())
        .prepare_same_vm_owned_term_term_build_recoverable(vec![source, alias], |atom| {
            Ok::<_, Infallible>(atom_registry::intern_atom(&atom))
        })
        .unwrap();
    let (prepared, retry_owned, retry_plan) = recoverable.into_parts();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let before = owner_projection_state(&owner);
    let failure = owner
        .install_prepared_same_vm_owned_term_term_build_with_fault(
            &domain.lease,
            Box::new([]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
            OwnedTermImportBatchFaultPoint::Copy(
                FragmentHeapCopyFaultPoint::AfterCandidateValidation,
            ),
        )
        .unwrap_err();
    assert_eq!(
        failure.rejection,
        RegionSetFragmentInstallRejection::PreparationPanicked
    );
    assert_eq!(owner_projection_state(&owner), before);

    let recoverable = retry_plan
        .prepare_same_vm_owned_term_term_build_recoverable(retry_owned, |atom| {
            Ok::<_, Infallible>(atom_registry::intern_atom(&atom))
        })
        .unwrap();
    let (prepared, retained_owned, retained_plan) = recoverable.into_parts();
    let commit = owner
        .install_prepared_same_vm_owned_term_term_build(
            &domain.lease,
            Box::new([]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let mut first = ExecutionWord::nil();
    let mut second = ExecutionWord::nil();
    assert!(
        owner
            .project_owner_tuple_element_into(commit.exported_root, 2, &mut first)
            .unwrap()
    );
    assert!(
        owner
            .project_owner_tuple_element_into(commit.exported_root, 3, &mut second)
            .unwrap()
    );
    assert_eq!(first, second, "retry preserves same-backing aliases");
    drop((retained_owned, retained_plan));
    // Supplied roles are available, not mandatory output roots. An unused
    // fresh compound must not fail copied-object reachability or renumber
    // the following used role.
    let unused = fragments
        .sealed_tuple(&[91])
        .0
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let used = fragments
        .sealed_tuple(&[97])
        .0
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let plan = PreparedTermBuildPlan::build(2, |builder, roots| {
        let chosen = builder.existing(roots.get(1).unwrap())?;
        let result = builder.tuple(&[chosen])?;
        builder.select_result(result)
    })
    .unwrap();
    let recoverable = plan
        .prepare_same_vm_owned_term_term_build_recoverable(vec![unused, used], |atom| {
            Ok::<_, Infallible>(atom_registry::intern_atom(&atom))
        })
        .unwrap();
    let (prepared, original_roles, original_plan) = recoverable.into_parts();
    assert_eq!(original_roles.len(), 2);
    let mut destination = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let result = destination
        .install_prepared_same_vm_owned_term_term_build(
            &domain.lease,
            Box::new([]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let mut chosen = ExecutionWord::nil();
    assert!(
        destination
            .project_owner_tuple_element_into(result.exported_root, 0, &mut chosen)
            .unwrap()
    );
    let mut value = ExecutionWord::nil();
    assert!(
        destination
            .project_owner_tuple_element_into(chosen, 0, &mut value)
            .unwrap()
    );
    assert_eq!(value, ExecutionWord::small(97).unwrap());
    destination.close();
    drop((original_roles, original_plan));
    owner.close();
}

#[test]
fn fused_scalar_integer_trace_apply_build_is_exact_and_fault_atomic() {
    use core::convert::Infallible;

    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let owned = fragments
        .sealed_tuple(&[83])
        .0
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let owned_alias = owned.clone();
    let prepared = owned_term_trace_apply_plan(2, domain.vm.mint_pid(139, 23).unwrap())
        .prepare_same_vm_owned_term_term_build(vec![owned, owned_alias], |atom| {
            Ok::<_, Infallible>(atom_registry::intern_atom(&atom))
        })
        .unwrap();
    let mut owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let stale = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let commit = owner
        .install_prepared_same_vm_owned_term_term_build(
            &domain.lease,
            Box::new([stale]),
            prepared,
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 47,
                old_binary_words: 53,
            },
        )
        .unwrap();
    assert_eq!(commit.report.replacement_young_binary_words, 47);
    assert_eq!(commit.report.replacement_old_binary_words, 53);
    owner
        .with_owner_term_ref(commit.exported_root, |result| {
            assert_eq!(result.tuple_arity().unwrap(), Some(5));
            result
                .with_tuple_element(1, |timestamp| {
                    assert_eq!(timestamp.tuple_arity().unwrap(), Some(3));
                    for (index, expected) in [
                        NumBigInt::from((1_u64 << 60) - 1),
                        NumBigInt::from(1_u64 << 60),
                        NumBigInt::from(u64::MAX),
                    ]
                    .into_iter()
                    .enumerate()
                    {
                        timestamp
                            .with_tuple_element(index, |value| {
                                assert_exact_integer(value, expected);
                            })
                            .unwrap()
                            .unwrap();
                    }
                })
                .unwrap()
                .unwrap();
            result
                .with_tuple_element(2, |apply_token| {
                    assert_eq!(apply_token.tuple_arity().unwrap(), Some(4));
                    apply_token
                        .with_tuple_element(3, |arity| {
                            assert_exact_integer(arity, i64::MAX);
                        })
                        .unwrap()
                        .unwrap();
                })
                .unwrap()
                .unwrap();
            result
                .with_tuple_element(3, |reason| {
                    assert_eq!(reason.tuple_arity().unwrap(), Some(1));
                    result
                        .with_tuple_element(4, |alias| {
                            assert!(reason.exact_equal(&alias).unwrap());
                        })
                        .unwrap()
                        .unwrap();
                })
                .unwrap()
                .unwrap();
        })
        .unwrap();
    owner.close();

    let mut owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let root = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    for fault in [
        OwnedTermImportBatchFaultPoint::BeforeOutputScratch,
        OwnedTermImportBatchFaultPoint::AfterCumulativeLayout,
        OwnedTermImportBatchFaultPoint::Copy(FragmentHeapCopyFaultPoint::AfterCandidateValidation),
        OwnedTermImportBatchFaultPoint::Copy(FragmentHeapCopyFaultPoint::BeforeSwap),
    ] {
        let owned = fragments
            .sealed_tuple(&[89])
            .0
            .into_owned_roots()
            .unwrap()
            .into_terms()
            .next()
            .unwrap();
        let survivor = owned.clone();
        let alias = owned.clone();
        let prepared = owned_term_trace_apply_plan(2, domain.vm.mint_pid(149, 29).unwrap())
            .prepare_same_vm_owned_term_term_build(vec![owned, alias], |atom| {
                Ok::<_, Infallible>(atom_registry::intern_atom(&atom))
            })
            .unwrap();
        let owner_before = owner_projection_state(&owner);
        let lifecycle_before = fragments.fragment_domain.lifecycle_snapshot();
        let failure = owner
            .install_prepared_same_vm_owned_term_term_build_with_fault(
                &domain.lease,
                Box::new([root]),
                prepared,
                RegionSetFragmentInstallVHeapBase {
                    young_binary_words: 59,
                    old_binary_words: 61,
                },
                fault,
            )
            .unwrap_err();
        assert!(matches!(
            failure.rejection,
            RegionSetFragmentInstallRejection::AllocationFailure
                | RegionSetFragmentInstallRejection::PreparationPanicked
        ));
        assert_eq!(owner_projection_state(&owner), owner_before);
        let identity = owner.root_scan_identity(&domain.lease).unwrap();
        owner.shallow_validate_root_word(&identity, root).unwrap();
        assert_eq!(
            fragments.fragment_domain.lifecycle_snapshot().retirements,
            lifecycle_before.retirements
        );
        drop(survivor);
    }
    owner.close();
}

#[test]
fn qualified_inline_literal_batch_is_nonmoving_and_retains_refused_inputs() {
    let domain = Domain::new();
    let other = Domain::new();
    let small = EtfTerm::SmallInteger(7);
    let atom = EtfTerm::Atom(Atom::known("inline_literal_atom"));
    let nil = EtfTerm::Nil;
    let tuple = EtfTerm::Tuple(vec![small.clone()]);
    let cohort = domain
        .lease
        .activate_module_literal_image(
            &[
                ModuleLiteralInput::etf(&small),
                ModuleLiteralInput::etf(&atom),
                ModuleLiteralInput::etf(&nil),
                ModuleLiteralInput::etf(&tuple),
            ],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let before = owner_projection_state(&owner);
    let prepared = prepare_module_literal_batch(&cohort, &[0, 1, 2], &domain.lease);
    let (prepared, failure) =
        match owner.try_install_prepared_inline_module_literal_batch(&other.lease, prepared) {
            Err(refusal) => refusal,
            _ => panic!("a foreign source lease must refuse the immediate batch"),
        };
    assert_eq!(
        failure.rejection,
        RegionSetFragmentInstallRejection::SourceVmMismatch
    );
    assert!(!failure.retirement_incident);
    assert_eq!(owner_projection_state(&owner), before);
    let (prepared, failure) = match owner.try_install_prepared_inline_module_literal_batch_inner(
        &domain.lease,
        prepared,
        OwnedTermImportBatchFaultSelector::selected(
            OwnedTermImportBatchFaultPoint::BeforeOutputScratch,
        ),
    ) {
        Err(refusal) => refusal,
        _ => panic!("output scratch refusal must retain the immediate batch"),
    };
    assert_eq!(
        failure.rejection,
        RegionSetFragmentInstallRejection::AllocationFailure
    );
    assert!(!failure.retirement_incident);
    assert_eq!(prepared.len(), 3);
    assert_eq!(owner_projection_state(&owner), before);
    let foreign_owner = RegionSetOwner::build_empty(&other.lease).unwrap();
    let (prepared, failure) = match foreign_owner
        .try_install_prepared_inline_module_literal_batch(&domain.lease, prepared)
    {
        Err(refusal) => refusal,
        _ => panic!("a foreign destination must refuse the immediate batch"),
    };
    assert!(matches!(
        failure.rejection,
        RegionSetFragmentInstallRejection::TermDomain(TermDomainClockRejection::DomainMismatch)
    ));
    let outputs =
        match owner.try_install_prepared_inline_module_literal_batch(&domain.lease, prepared) {
            Ok(Ok(outputs)) => outputs,
            _ => panic!("the retained same-VM immediate batch must retry successfully"),
        };
    assert_eq!(
        outputs.as_ref(),
        &[
            ExecutionWord::small(7).unwrap(),
            ExecutionWord::atom(
                atom_registry::intern_atom(&Atom::known("inline_literal_atom")).index()
            )
            .unwrap(),
            ExecutionWord::nil(),
        ]
    );
    assert_eq!(owner_projection_state(&owner), before);
    let mut foreign_destination = RegionSetOwner::build_empty(&other.lease).unwrap();
    let foreign_before = owner_projection_state(&foreign_destination);
    for roles in [&[0, 1, 2][..], &[0, 3][..]] {
        let lifecycle = domain.lease.fragment_lifecycle_snapshot_for_test();
        let prepared = prepare_module_literal_batch(&cohort, roles, &domain.lease);
        let failure = foreign_destination
            .install_prepared_same_vm_module_literal_batch(
                &other.lease,
                Box::new([]),
                prepared,
                RegionSetFragmentInstallVHeapBase::default(),
            )
            .unwrap_err();
        assert_eq!(
            failure.rejection,
            RegionSetFragmentInstallRejection::SourceVmMismatch
        );
        assert!(!failure.retirement_incident);
        assert_eq!(owner_projection_state(&foreign_destination), foreign_before);
        assert_eq!(
            domain.lease.fragment_lifecycle_snapshot_for_test(),
            lifecycle
        );

        let prepared = prepare_module_literal_batch(&cohort, roles, &domain.lease);
        let failure = foreign_destination
            .install_prepared_same_vm_module_literal_batch(
                &domain.lease,
                Box::new([]),
                prepared,
                RegionSetFragmentInstallVHeapBase::default(),
            )
            .unwrap_err();
        assert_eq!(
            failure.rejection,
            RegionSetFragmentInstallRejection::TermDomain(TermDomainClockRejection::DomainMismatch)
        );
        assert!(!failure.retirement_incident);
        assert_eq!(owner_projection_state(&foreign_destination), foreign_before);
        assert_eq!(
            domain.lease.fragment_lifecycle_snapshot_for_test(),
            lifecycle
        );
    }
    let mixed = prepare_module_literal_batch(&cohort, &[0, 3], &domain.lease);
    let lifecycle = domain.lease.fragment_lifecycle_snapshot_for_test();
    let mixed = match owner.try_install_prepared_inline_module_literal_batch(&domain.lease, mixed) {
        Ok(Err(mixed)) => mixed,
        _ => panic!("a mixed batch must retain the ordinary inventory path"),
    };
    assert_eq!(mixed.len(), 2);
    assert_eq!(
        domain.lease.fragment_lifecycle_snapshot_for_test(),
        lifecycle
    );
    assert_eq!(owner_projection_state(&owner), before);
    let mut destination = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let installed = destination
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([]),
            mixed,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    assert_eq!(installed.exported_roots.len(), 2);
    assert_eq!(
        installed.exported_roots[0],
        ExecutionWord::small(7).unwrap()
    );
    assert_eq!(
        destination
            .with_owner_term_ref(installed.exported_roots[1], |term| term.tuple_arity())
            .unwrap()
            .unwrap(),
        Some(1)
    );
}

#[test]
fn lexical_map_fields_read_flat_and_store_children_without_detaching() {
    let domain = Domain::new();
    let name = Atom::known("field");
    let nested = EtfTerm::Map(
        (0_u8..40)
            .map(|key| (EtfTerm::SmallInteger(key), EtfTerm::SmallInteger(key)))
            .chain([(
                EtfTerm::Atom(Atom::known("leaf")),
                EtfTerm::SmallInteger(53),
            )])
            .collect(),
    );
    let fields = vec![
        (
            EtfTerm::Atom(name.clone()),
            EtfTerm::Tuple(vec![
                EtfTerm::SmallInteger(17),
                EtfTerm::List {
                    elements: vec![EtfTerm::Binary(b"value".to_vec())],
                    tail: Box::new(EtfTerm::Nil),
                },
                nested,
            ]),
        ),
        (
            EtfTerm::Binary(b"field".to_vec()),
            EtfTerm::SmallInteger(29),
        ),
    ];
    for hamt in [false, true] {
        let mut pairs = fields.clone();
        if hamt {
            pairs.extend(
                (0_u8..40).map(|key| (EtfTerm::SmallInteger(key), EtfTerm::SmallInteger(key))),
            );
        }
        let term = EtfTerm::Map(pairs);
        let cohort = domain
            .lease
            .activate_module_literal_image(
                &[ModuleLiteralInput::etf(&term)],
                module_literal_activation_identity(),
                |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
            )
            .unwrap();
        let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let installed = owner
            .install_prepared_same_vm_module_literal_batch(
                &domain.lease,
                Box::new([]),
                prepare_module_literal_batch(&cohort, &[0], &domain.lease),
                RegionSetFragmentInstallVHeapBase::default(),
            )
            .unwrap();
        let mut roots = installed.exported_roots;
        drop(cohort);
        for collect in [false, true] {
            if collect {
                owner
                    .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Full, &mut roots)
                    .unwrap();
            }
            let before = owner_projection_state(&owner);
            owner
                .with_term_ref(&domain.lease, roots[0], |map| {
                    // A large Store must follow its hash route even though the
                    // total size exceeds this local candidate-work bound.
                    map.with_atom_map_value(&name, 2, |field| {
                        field
                            .with_tuple_element(0, |value| assert_eq!(value.as_small(), Some(17)))
                            .unwrap()
                            .unwrap();
                        field
                            .with_tuple_element(2, |nested| {
                                assert!(nested.is_map().unwrap());
                                assert_eq!(
                                    nested
                                        .with_atom_map_value(&Atom::known("leaf"), 64, |value| {
                                            value.as_small()
                                        })
                                        .unwrap(),
                                    Some(Some(53))
                                );
                            })
                            .unwrap()
                            .unwrap();
                        field
                            .with_tuple_element(1, |list| {
                                list.with_cons(|head, tail| {
                                    assert_eq!(
                                        head.with_binary_bytes(|bytes| bytes.to_vec()).unwrap(),
                                        Some(b"value".to_vec())
                                    );
                                    assert!(tail.is_nil());
                                })
                                .unwrap()
                                .unwrap();
                            })
                            .unwrap()
                            .unwrap();
                    })
                    .unwrap()
                    .unwrap();
                    assert_eq!(
                        map.with_binary_map_value(b"field", 2, |value| value.as_small())
                            .unwrap(),
                        Some(Some(29))
                    );
                    assert!(
                        map.with_binary_map_value(b"missing", 2, |_| ())
                            .unwrap()
                            .is_none()
                    );
                    assert!(
                        map.with_atom_map_value(&Atom::known("missing"), 2, |_| ())
                            .unwrap()
                            .is_none()
                    );
                    assert!(matches!(
                        map.with_atom_map_value(&name, 0, |_| ()),
                        Err(RegionSetMapLookupRejection::Limit { .. })
                    ));
                })
                .unwrap();
            assert_eq!(owner_projection_state(&owner), before);
        }
        owner.close();
    }
}

#[test]
fn lexical_map_fields_preserve_hybrid_resource_and_signed_integer_boundaries() {
    let domain = Domain::new();
    let base_name = Atom::known("base");
    let overlay_name = Atom::known("updated");
    let nested_name = Atom::known("nested");
    let leaf_name = Atom::known("leaf");
    let nested_store = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domain.vm.clone(),
            (0..40)
                .map(|value| (persistent_small(value), persistent_small(value)))
                .chain([(
                    PersistentRoot::inline(PortableImmediate::atom(leaf_name.clone())),
                    persistent_small(53),
                )])
                .collect(),
        )
        .unwrap(),
    );
    let nested_value = PersistentRoot::from_nested_store_edge(
        PersistentNestedStoreEdge::from_shared(nested_store),
    );
    let base = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domain.vm.clone(),
            vec![
                (
                    PersistentRoot::inline(PortableImmediate::atom(base_name.clone())),
                    persistent_small(41),
                ),
                (
                    PersistentRoot::inline(PortableImmediate::atom(nested_name.clone())),
                    nested_value,
                ),
            ],
        )
        .unwrap(),
    );
    let overlay_key = PersistentRoot::inline(PortableImmediate::atom(overlay_name.clone()));
    let hash = base.map_update_hash_for_test(&overlay_key).unwrap();
    let (resource_ref, _, drops) = resource_fixture(None);
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(ResidentDescriptorInput::MapOrigin(
                    ResidentMapOriginDescriptor::new([
                        ExecutionWord::atom(atom_registry::intern_atom(&overlay_name).index())
                            .unwrap(),
                        external_word(2),
                    ]),
                )),
                Some(resource(resource_ref)),
            ]
            .into_boxed_slice(),
            hamt_descriptors: vec![hybrid_hamt_descriptor_for_store_origin_hash(
                base, 2, 1, hash,
            )]
            .into_boxed_slice(),
            descriptor_capacity: 3,
        },
    )
    .unwrap();
    let mut roots = vec![external_word(3)];
    for collect in [false, true] {
        if collect {
            owner
                .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Full, &mut roots)
                .unwrap();
        }
        owner
            .with_term_ref(&domain.lease, roots[0], |map| {
                assert_eq!(
                    map.with_atom_map_value(&base_name, 2, |value| value.as_small())
                        .unwrap(),
                    Some(Some(41))
                );
                map.with_atom_map_value(&nested_name, 2, |nested| {
                    assert_eq!(
                        nested
                            .with_atom_map_value(&leaf_name, 2, |value| value.as_small())
                            .unwrap(),
                        Some(Some(53))
                    );
                })
                .unwrap()
                .unwrap();
                assert_eq!(
                    map.with_atom_map_value(&overlay_name, 2, |value| {
                        assert!(!value.is_nil());
                        assert_eq!(value.as_i64().unwrap(), None);
                    })
                    .unwrap(),
                    Some(())
                );
                assert!(
                    map.with_binary_map_value(overlay_name.as_str().as_bytes(), 2, |_| ())
                        .unwrap()
                        .is_none()
                );
                assert!(
                    map.with_atom_map_value(&Atom::known("absent"), 2, |_| ())
                        .unwrap()
                        .is_none()
                );
            })
            .unwrap();
        assert_eq!(drops.load(Ordering::SeqCst), 0);
    }
    owner.close();
    assert_eq!(drops.load(Ordering::SeqCst), 1);

    let values = [
        i64::MIN,
        -(1_i64 << 60) - 1,
        -(1_i64 << 60),
        (1_i64 << 60) - 1,
        1_i64 << 60,
        i64::MAX,
    ];
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let fields = values
            .iter()
            .enumerate()
            .map(|(index, value)| {
                builder.signed_integer(*value).map(|value| {
                    (
                        Atom::from_utf8(format!("n{index}").as_bytes()).unwrap(),
                        value,
                    )
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        let map = builder.ordered_atom_map(&fields)?;
        builder.select_result(map)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let installed = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap();
    owner
        .with_term_ref(&domain.lease, installed.exported_root, |map| {
            for (index, expected) in values.iter().enumerate() {
                let key = Atom::from_utf8(format!("n{index}").as_bytes()).unwrap();
                assert_eq!(
                    map.with_atom_map_value(&key, values.len(), |value| value.as_i64())
                        .unwrap(),
                    Some(Ok(Some(*expected)))
                );
            }
        })
        .unwrap();
    owner.close();
}

#[test]
fn activated_module_literal_import_freezes_flat_order_and_builds_hamt() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let flat = EtfTerm::Map(vec![
        (EtfTerm::SmallInteger(2), EtfTerm::SmallInteger(20)),
        (EtfTerm::SmallInteger(1), EtfTerm::SmallInteger(10)),
    ]);
    let hamt = EtfTerm::Map(
        (0_u8..33)
            .rev()
            .map(|key| (EtfTerm::SmallInteger(key), EtfTerm::SmallInteger(key + 1)))
            .collect(),
    );
    let before = domain.lease.fragment_lifecycle_snapshot_for_test();
    let cohort = domain
        .lease
        .activate_module_literal_image(
            &[
                ModuleLiteralInput::etf(&flat),
                ModuleLiteralInput::etf(&hamt),
            ],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    assert_eq!(cohort.roles().len(), 2);

    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let (existing_fragment, _) = fragments.sealed_tuple(&[41]);
    let existing = owner
        .install_fragment_root_batch(
            &domain.lease,
            Box::new([]),
            existing_fragment,
            1,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let stale_existing = existing.exported_roots[0];

    let prepared = prepare_module_literal_batch(&cohort, &[0], &domain.lease);
    let installed_flat = owner
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([stale_existing]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let rewritten_existing = installed_flat.rewritten_existing_roots.as_ref().unwrap()[0];
    assert!(
        owner
            .with_term_ref(&domain.lease, stale_existing, |_| ())
            .is_err()
    );
    owner
        .with_term_ref(&domain.lease, rewritten_existing, |term| {
            assert_eq!(term.tuple_arity().unwrap(), Some(1));
        })
        .unwrap();
    let flat_root = installed_flat.exported_roots[0];
    let after_flat = owner_projection_state(&owner);
    let DescriptorProjectionState::FlatMap {
        pair_count,
        order,
        children,
        ..
    } = &after_flat.descriptors[0]
    else {
        panic!("a small activated literal must install as FlatMap");
    };
    assert_eq!(*pair_count, 2);
    assert_eq!(*order, FlatMapPhysicalOrder::CanonicalAtBuild);
    let flat_values = children
        .iter()
        .map(|word| match word.decode().unwrap() {
            DecodedExecutionWord::Small(value) => value,
            _ => panic!("the flat fixture contains only small values"),
        })
        .collect::<Vec<_>>();
    assert_eq!(flat_values, [1, 10, 2, 20]);

    let prepared = prepare_module_literal_batch(&cohort, &[1], &domain.lease);
    let installed_hamt = owner
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([rewritten_existing, flat_root]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    assert_eq!(installed_hamt.report.exported_roots, 1);
    assert_eq!(installed_hamt.report.imported_young_binary_words, 0);
    assert_eq!(installed_hamt.report.imported_young_binary_leases, 0);
    let after_hamt = owner_projection_state(&owner);
    assert_eq!(after_hamt.descriptors.len(), 2);
    assert!(matches!(
        after_hamt.descriptors[1],
        DescriptorProjectionState::HamtMap { .. }
    ));
    for root in installed_hamt
        .rewritten_existing_roots
        .as_ref()
        .unwrap()
        .iter()
        .copied()
        .chain(installed_hamt.exported_roots.iter().copied())
    {
        owner.with_term_ref(&domain.lease, root, |_| ()).unwrap();
    }
    let after = domain.lease.fragment_lifecycle_snapshot_for_test();
    assert_eq!(after.live_registrations, before.live_registrations + 1);
    drop(cohort);
    // The installed HAMT retains its semantic forest and the forest's
    // fragment roots until the resident owner releases that descriptor.
    assert_eq!(
        domain
            .lease
            .fragment_lifecycle_snapshot_for_test()
            .live_registrations,
        before.live_registrations + 1
    );
    owner
        .with_term_ref(&domain.lease, installed_hamt.exported_roots[0], |_| ())
        .unwrap();
    owner.close();
    let retired = domain.lease.fragment_lifecycle_snapshot_for_test();
    assert_eq!(retired.live_registrations, before.live_registrations);
    assert_eq!(retired.retirements, before.retirements + 1);
}

#[test]
fn activated_nested_hamt_import_retains_only_store_owned_fragment_roots() {
    let domain = Domain::new();
    let nested = EtfTerm::Map(
        (0_u8..33)
            .map(|key| (EtfTerm::SmallInteger(key), EtfTerm::SmallInteger(key + 1)))
            .collect(),
    );
    let tuple = EtfTerm::Tuple(vec![EtfTerm::SmallInteger(73)]);
    let outer = EtfTerm::Map(
        (0_u8..33)
            .map(|key| {
                let value = match key {
                    0 => nested.clone(),
                    1 => tuple.clone(),
                    _ => EtfTerm::SmallInteger(key + 1),
                };
                (EtfTerm::SmallInteger(key), value)
            })
            .collect(),
    );
    let before = domain.lease.fragment_lifecycle_snapshot_for_test();
    let cohort = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&outer)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let mut first_owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let first_commit = first_owner
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([]),
            prepare_module_literal_batch(&cohort, &[0], &domain.lease),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let first_state = owner_projection_state(&first_owner);
    let DescriptorProjectionState::HamtMap {
        store_address: first_store,
        observation: first_observation,
        ..
    } = &first_state.descriptors[0]
    else {
        panic!("the outer literal must install as HAMT");
    };
    first_owner
        .with_term_ref(&domain.lease, first_commit.exported_roots[0], |_| ())
        .unwrap();

    let mut second_owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let second_commit = second_owner
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([]),
            prepare_module_literal_batch(&cohort, &[0], &domain.lease),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let second_state = owner_projection_state(&second_owner);
    let DescriptorProjectionState::HamtMap {
        store_address: second_store,
        observation: second_observation,
        ..
    } = &second_state.descriptors[0]
    else {
        panic!("the second literal must install as HAMT");
    };
    assert_eq!(*first_store, *second_store);
    assert_eq!(*first_observation, *second_observation);
    second_owner
        .with_term_ref(&domain.lease, second_commit.exported_roots[0], |_| ())
        .unwrap();
    let retained = domain.lease.fragment_lifecycle_snapshot_for_test();
    assert_eq!(retained.live_registrations, before.live_registrations + 1);

    first_owner.close();
    assert_eq!(
        domain
            .lease
            .fragment_lifecycle_snapshot_for_test()
            .live_registrations,
        before.live_registrations + 1
    );
    second_owner.close();
    drop(cohort);
    let retired = domain.lease.fragment_lifecycle_snapshot_for_test();
    assert_eq!(retired.live_registrations, before.live_registrations);
    assert_eq!(retired.retirements, before.retirements + 1);
}

#[test]
fn activated_direct_literal_graph_appends_without_relocating_retained_roots() {
    let domain = Domain::new();
    let literal = EtfTerm::Tuple(vec![
        EtfTerm::SmallInteger(73),
        EtfTerm::List {
            elements: vec![
                EtfTerm::Tuple(vec![EtfTerm::SmallInteger(7), EtfTerm::SmallInteger(9)]),
                EtfTerm::SmallInteger(11),
            ],
            tail: Box::new(EtfTerm::Tuple(vec![EtfTerm::SmallInteger(13)])),
        },
        EtfTerm::Binary(vec![0x12, 0x34, 0x56]),
        EtfTerm::BitBinary(erly_etf::BitBinary::new(vec![0xa0], 3).unwrap()),
    ]);
    let cohort = domain
        .lease
        .activate_module_literal_image(
            &[
                ModuleLiteralInput::etf(&literal),
                ModuleLiteralInput::etf(&EtfTerm::SmallInteger(7)),
                ModuleLiteralInput::etf(&EtfTerm::Atom(Atom::known("inline_literal_atom"))),
                ModuleLiteralInput::etf(&EtfTerm::Nil),
            ],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let mut inline_owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let inline_before = owner_projection_state(&inline_owner);
    assert_eq!(
        inline_owner.requested_bytes().unwrap(),
        size_of::<B5Header>()
    );
    let prepared = prepare_module_literal_batch(&cohort, &[1, 2, 3], &domain.lease);
    let (prepared, failure) = inline_owner
        .try_install_prepared_direct_module_literal_batch_inner(
            &domain.lease,
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
            OwnedTermImportBatchFaultSelector::selected(
                OwnedTermImportBatchFaultPoint::BeforeOutputScratch,
            ),
            |_| {},
        )
        .err()
        .expect("the all-inline source still observes output-scratch refusal");
    assert!(!failure.retirement_incident);
    assert_eq!(owner_projection_state(&inline_owner), inline_before);
    let inline = match inline_owner.try_install_prepared_direct_module_literal_batch(
        &domain.lease,
        prepared,
        RegionSetFragmentInstallVHeapBase {
            young_binary_words: 41,
            old_binary_words: 43,
        },
        |_| {},
    ) {
        Ok(Ok(commit)) => commit,
        _ => panic!("inline literals fit a header-only owner without backing"),
    };
    assert!(inline.rewritten_existing_roots.is_none());
    assert!(!inline.retirement_incident);
    assert_eq!(inline.exported_roots.len(), 3);
    assert_eq!(inline.exported_roots[0], ExecutionWord::small(7).unwrap());
    assert_eq!(
        inline.exported_roots[1],
        ExecutionWord::atom(
            atom_registry::intern_atom(&Atom::known("inline_literal_atom")).index()
        )
        .unwrap()
    );
    assert_eq!(inline.exported_roots[2], ExecutionWord::nil());
    assert_eq!(inline.report.replacement_young_binary_words, 41);
    assert_eq!(inline.report.replacement_old_binary_words, 43);
    assert_eq!(owner_projection_state(&inline_owner), inline_before);
    inline_owner.close();
    let fixture = binary_graph_fixture(&domain);
    let descriptor = LiveB5Source::open(&fixture.owner).unwrap().descriptor;
    let grown = match fixture.owner.grow_stopped(
        fixture.roots,
        B5Growth {
            young_capacity: descriptor.young_capacity + 32,
            old_capacity: descriptor.old_capacity,
            cold_capacity: descriptor.cold_capacity,
        },
    ) {
        Ok(grown) => grown,
        Err(failure) => panic!("fixture growth refused: {:?}", failure.rejection),
    };
    let mut owner = grown.owner;
    let roots = grown.roots;
    let base = owner.scan_binary_vheap(&roots).unwrap();
    let before = owner_projection_state(&owner);
    // A foreign destination retains the exact batch for its original VM.
    let foreign = Domain::new();
    let batch = prepare_module_literal_batch(&cohort, &[0, 0], &domain.lease);
    let (batch, refusal) = owner
        .try_install_prepared_direct_module_literal_batch(
            &foreign.lease,
            batch,
            RegionSetFragmentInstallVHeapBase::default(),
            |_| {},
        )
        .err()
        .expect("a foreign destination must refuse");
    assert_eq!(
        refusal.rejection,
        RegionSetFragmentInstallRejection::SourceVmMismatch
    );
    assert!(!refusal.retirement_incident);
    assert_eq!(batch.len(), 2);
    assert_eq!(owner_projection_state(&owner), before);
    assert!(!batch.retire_contained());

    // Capacity refusal preserves the source for the ordinary complete-root
    // transaction. This separate owner genuinely has no resident roots.
    let mut empty = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let empty_before = owner_projection_state(&empty);
    let batch = prepare_module_literal_batch(&cohort, &[0, 0], &domain.lease);
    let batch = match empty.try_install_prepared_direct_module_literal_batch(
        &domain.lease,
        batch,
        RegionSetFragmentInstallVHeapBase::default(),
        |_| {},
    ) {
        Ok(Err(batch)) => batch,
        _ => panic!("an empty owner needs the ordinary capacity fallback"),
    };
    assert_eq!(owner_projection_state(&empty), empty_before);
    assert_eq!(batch.len(), 2);
    let fallback = empty
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([]),
            batch,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    assert_eq!(
        fallback.exported_roots[0].raw(),
        fallback.exported_roots[1].raw()
    );
    empty
        .with_term_ref(&domain.lease, fallback.exported_roots[0], |_| ())
        .unwrap();
    empty.close();

    for fault in [
        FragmentHeapCopyFaultPoint::AfterPlanning,
        FragmentHeapCopyFaultPoint::AfterImportedWord(1),
        FragmentHeapCopyFaultPoint::AfterImportedWord(22),
        FragmentHeapCopyFaultPoint::AfterImportedStartByte(1),
        FragmentHeapCopyFaultPoint::AfterExportedRoot(1),
        FragmentHeapCopyFaultPoint::AfterCandidateValidation,
        FragmentHeapCopyFaultPoint::BeforeFinalMatch,
        FragmentHeapCopyFaultPoint::BeforeSwap,
    ] {
        let batch = prepare_module_literal_batch(&cohort, &[0, 0], &domain.lease);
        let (batch, failure) = owner
            .try_install_prepared_direct_module_literal_batch_inner(
                &domain.lease,
                batch,
                RegionSetFragmentInstallVHeapBase {
                    young_binary_words: base.young_words,
                    old_binary_words: base.old_words,
                },
                OwnedTermImportBatchFaultSelector::selected(OwnedTermImportBatchFaultPoint::Copy(
                    fault,
                )),
                |_| {},
            )
            .err()
            .unwrap_or_else(|| panic!("direct shortcut must refuse at {fault:?}"));
        assert!(!failure.retirement_incident);
        assert_eq!(owner_projection_state(&owner), before);
        assert_eq!(batch.len(), 2);
        // Retry the same returned receipt through the ordinary transaction.
        assert!(
            owner
                .install_prepared_same_vm_module_literal_batch_with_fault(
                    &domain.lease,
                    roots.clone(),
                    batch,
                    RegionSetFragmentInstallVHeapBase {
                        young_binary_words: base.young_words,
                        old_binary_words: base.old_words,
                    },
                    OwnedTermImportBatchFaultPoint::Copy(fault),
                )
                .is_err()
        );
        assert_eq!(owner_projection_state(&owner), before);
        assert!(
            owner
                .install_prepared_same_vm_module_literal_batch_with_fault(
                    &domain.lease,
                    roots.clone(),
                    prepare_module_literal_batch(&cohort, &[0, 0], &domain.lease),
                    RegionSetFragmentInstallVHeapBase {
                        young_binary_words: base.young_words,
                        old_binary_words: base.old_words,
                    },
                    OwnedTermImportBatchFaultPoint::Copy(fault),
                )
                .is_err(),
            "direct graph import must refuse at {fault:?}"
        );
        assert_eq!(owner_projection_state(&owner), before);
    }
    let prepared = prepare_module_literal_batch(&cohort, &[0, 0], &domain.lease);
    let commit = owner
        .try_install_prepared_direct_module_literal_batch(
            &domain.lease,
            prepared,
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: base.young_words,
                old_binary_words: base.old_words,
            },
            |_| {},
        )
        .unwrap_or_else(|(_, failure)| panic!("direct install refused: {failure:?}"))
        .unwrap_or_else(|_| panic!("the reserved direct tail must fit"));
    assert!(commit.rewritten_existing_roots.is_none());
    let after = owner_projection_state(&owner);
    assert_eq!(after.base_address, before.base_address);
    assert_eq!(after.requested_bytes, before.requested_bytes);
    assert_eq!(after.descriptors, before.descriptors);
    assert_eq!(after.descriptor.cold_len, before.descriptor.cold_len);
    assert_eq!(after.descriptor.young_len, before.descriptor.young_len + 22);
    for (previous, current) in before.direct_words.iter().zip(after.direct_words.iter()) {
        if previous.0 == DirectSpace::Old || previous.1 < before.descriptor.young_len {
            assert_eq!(previous, current);
        }
    }
    for root in roots.iter().copied() {
        owner.with_term_ref(&domain.lease, root, |_| ()).unwrap();
    }
    assert_eq!(commit.exported_roots.len(), 2);
    assert_eq!(commit.exported_roots[0], commit.exported_roots[1]);
    assert_eq!(
        commit.report.replacement_young_binary_words,
        base.young_words
    );
    assert_eq!(commit.report.replacement_old_binary_words, base.old_words);
    assert_eq!(commit.report.imported_young_binary_words, 0);
    assert_eq!(commit.report.imported_young_binary_leases, 0);
    assert_eq!(commit.report.imported_allocation_words, 0);
    owner
        .with_owner_term_ref(commit.exported_roots[0], |tuple| {
            assert_eq!(tuple.tuple_arity().unwrap(), Some(4));
            tuple
                .with_tuple_element(2, |binary| {
                    assert_eq!(binary.bitstring_bit_len().unwrap(), Some(24));
                    let mut bytes = [0; 3];
                    assert!(binary.copy_binary_window(0, &mut bytes).unwrap());
                    assert_eq!(bytes, [0x12, 0x34, 0x56]);
                })
                .unwrap()
                .unwrap();
            tuple
                .with_tuple_element(3, |bits| {
                    assert_eq!(bits.bitstring_bit_len().unwrap(), Some(3));
                    let mut builder = BinaryBuilder::try_with_bit_capacity(3).unwrap();
                    assert_eq!(
                        bits.push_bitstring_into(&mut builder, None, 1)
                            .unwrap()
                            .unwrap(),
                        3
                    );
                    assert_eq!(builder.finish_bits(), (vec![0xa0], 3));
                })
                .unwrap()
                .unwrap();
            tuple
                .with_tuple_element(0, |value| assert_eq!(value.as_small(), Some(73)))
                .unwrap()
                .unwrap();
            tuple
                .with_tuple_element(1, |list| {
                    list.with_cons(|head, tail| {
                        assert_eq!(head.tuple_arity().unwrap(), Some(2));
                        head.with_tuple_element(0, |value| assert_eq!(value.as_small(), Some(7)))
                            .unwrap()
                            .unwrap();
                        head.with_tuple_element(1, |value| assert_eq!(value.as_small(), Some(9)))
                            .unwrap()
                            .unwrap();
                        tail.with_cons(|head, tail| {
                            assert_eq!(head.as_small(), Some(11));
                            assert_eq!(tail.tuple_arity().unwrap(), Some(1));
                            tail.with_tuple_element(0, |value| {
                                assert_eq!(value.as_small(), Some(13))
                            })
                            .unwrap()
                            .unwrap();
                        })
                        .unwrap()
                        .unwrap();
                    })
                    .unwrap()
                    .unwrap();
                })
                .unwrap()
                .unwrap();
        })
        .unwrap();
    assert_eq!(owner.scan_binary_vheap(&roots).unwrap(), base);
    let origins = owner.live_header().unwrap().literal_origins.clone();
    assert!(!origins.is_empty());
    let original_root_count = roots.len();
    let mut all_roots = roots.into_vec();
    all_roots.extend(commit.exported_roots.iter().copied());
    let mut collected = owner
        .collect_stopped(all_roots.into_boxed_slice())
        .ok()
        .expect("complete roots preserve literal origins through collection");
    assert_eq!(collected.retirement_incident, None);
    assert_eq!(
        collected.roots[original_root_count],
        collected.roots[original_root_count + 1]
    );
    let forwarded = &collected.owner.live_header().unwrap().literal_origins;
    assert_eq!(forwarded.len(), origins.len());
    for origin in &origins {
        let current = forwarded
            .iter()
            .find(|current| {
                current.origin.same_source(&origin.origin)
                    && current.source_root == origin.source_root
            })
            .expect("each surviving exact source coordinate is forwarded");
        collected
            .owner
            .with_term_ref(&domain.lease, current.word, |_| ())
            .expect("forwarded metadata names the current owner");
    }
    // The surviving origin qualifies the same immutable graph after GC.
    // Reimport must reuse its forwarded coordinate without any allocation
    // debit or change to the physical young and cold inventories.
    let before_reimport = owner_projection_state(&collected.owner);
    let forwarded_root = collected.roots[original_root_count];
    let borrowed = collected
        .owner
        .try_reuse_activated_module_literals(
            &domain.lease,
            2,
            |_| {
                cohort
                    .select_role(&cohort.roles()[0])
                    .ok_or(crate::ModuleLiteralValueBatchPreparationRejection::InvalidRole)
            },
            |_| {},
        )
        .unwrap()
        .expect("forwarded original origins need no import preparation");
    assert_eq!(borrowed.as_ref(), &[forwarded_root, forwarded_root]);
    assert_eq!(owner_projection_state(&collected.owner), before_reimport);
    for fault in [
        FragmentHeapCopyFaultPoint::AfterPlanning,
        FragmentHeapCopyFaultPoint::AfterExportedRoot(1),
        FragmentHeapCopyFaultPoint::BeforeFinalMatch,
        FragmentHeapCopyFaultPoint::BeforeSwap,
    ] {
        let refusal = collected
            .owner
            .try_reuse_activated_module_literals_inner(
                &domain.lease,
                2,
                |_| {
                    cohort
                        .select_role(&cohort.roles()[0])
                        .ok_or(crate::ModuleLiteralValueBatchPreparationRejection::InvalidRole)
                },
                |_| {},
                OwnedTermImportBatchFaultSelector::selected(OwnedTermImportBatchFaultPoint::Copy(
                    fault,
                )),
            )
            .unwrap_err();
        assert_eq!(
            refusal.rejection,
            RegionSetFragmentInstallRejection::PreparationPanicked
        );
        assert_eq!(owner_projection_state(&collected.owner), before_reimport);
    }
    let missing = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let missing_before = owner_projection_state(&missing);
    assert!(
        missing
            .try_reuse_activated_module_literals(
                &domain.lease,
                2,
                |_| cohort
                    .select_role(&cohort.roles()[0])
                    .ok_or(crate::ModuleLiteralValueBatchPreparationRejection::InvalidRole),
                |_| {},
            )
            .unwrap()
            .is_none()
    );
    assert_eq!(owner_projection_state(&missing), missing_before);
    missing.close();
    let foreign = Domain::new();
    let refusal = collected
        .owner
        .try_reuse_activated_module_literals(
            &foreign.lease,
            2,
            |_| {
                cohort
                    .select_role(&cohort.roles()[0])
                    .ok_or(crate::ModuleLiteralValueBatchPreparationRejection::InvalidRole)
            },
            |_| {},
        )
        .unwrap_err();
    assert!(matches!(
        refusal.rejection,
        RegionSetFragmentInstallRejection::TermDomain(_)
            | RegionSetFragmentInstallRejection::SourceVmMismatch
    ));
    assert_eq!(owner_projection_state(&collected.owner), before_reimport);
    let prepared = prepare_module_literal_batch(&cohort, &[0, 0], &domain.lease);
    let reimport = collected
        .owner
        .try_install_prepared_direct_module_literal_batch(
            &domain.lease,
            prepared,
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: base.young_words,
                old_binary_words: base.old_words,
            },
            |_| {},
        )
        .unwrap_or_else(|(_, failure)| panic!("forwarded literal reuse refused: {failure:?}"))
        .unwrap_or_else(|_| panic!("forwarded literal reuse requires no tail capacity"));
    assert!(reimport.rewritten_existing_roots.is_none());
    assert_eq!(
        reimport.exported_roots.as_ref(),
        &[forwarded_root, forwarded_root]
    );
    assert_eq!(reimport.report.imported_allocation_words, 0);
    assert_eq!(reimport.report.imported_young_binary_words, 0);
    assert_eq!(owner_projection_state(&collected.owner), before_reimport);
    drop(cohort);

    let original_roots = collected.roots[..original_root_count]
        .to_vec()
        .into_boxed_slice();
    let collected = collected
        .owner
        .collect_stopped(original_roots)
        .ok()
        .expect("dropping literal roots collects their weak origins");
    assert_eq!(collected.retirement_incident, None);
    assert!(
        collected
            .owner
            .live_header()
            .unwrap()
            .literal_origins
            .is_empty()
    );
    collected.owner.close();

    // The ordinary Move literal contains a tuple and two distinct empty
    // map objects. Their direct and cold tails publish together.
    let empty_maps = EtfTerm::Tuple(vec![EtfTerm::Map(Vec::new()), EtfTerm::Map(Vec::new())]);
    let nonempty_map = EtfTerm::Map(vec![(
        EtfTerm::SmallInteger(0),
        EtfTerm::List {
            elements: vec![EtfTerm::SmallInteger(0)],
            tail: Box::new(EtfTerm::Nil),
        },
    )]);
    let external_fun = EtfTerm::Export(erly_etf::Export {
        module: Atom::known("maps"),
        function: Atom::known("remove"),
        arity: 2,
    });
    let mixed_literal = EtfTerm::Tuple(vec![nonempty_map.clone(), external_fun.clone()]);
    let cohort = domain
        .lease
        .activate_module_literal_image(
            &[
                ModuleLiteralInput::etf(&empty_maps),
                ModuleLiteralInput::etf(&nonempty_map),
                ModuleLiteralInput::etf(&external_fun),
                ModuleLiteralInput::etf(&mixed_literal),
            ],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    for literal_index in 0..4 {
        let faults = if literal_index == 0 {
            vec![None, Some(FragmentHeapCopyFaultPoint::BeforeSwap)]
        } else if literal_index == 1 {
            vec![
                None,
                Some(FragmentHeapCopyFaultPoint::BeforeFlatMapDestinationChildrenBox),
                Some(FragmentHeapCopyFaultPoint::AfterImportedFlatMapChild { map: 1, child: 2 }),
                Some(FragmentHeapCopyFaultPoint::BeforeSwap),
            ]
        } else {
            vec![
                None,
                Some(FragmentHeapCopyFaultPoint::BeforeFunDestinationChildrenBox),
                Some(FragmentHeapCopyFaultPoint::BeforeSwap),
            ]
        };
        for fault in faults {
            let refuse_before_swap = fault.is_some();
            let fixture = binary_graph_fixture(&domain);
            let descriptor = LiveB5Source::open(&fixture.owner).unwrap().descriptor;
            // Ordinary growth reserves typed record bytes as well as cold slots.
            let grown = match fixture.owner.grow_stopped(
                fixture.roots,
                B5Growth {
                    young_capacity: descriptor.young_capacity + 5,
                    old_capacity: descriptor.old_capacity,
                    cold_capacity: descriptor.cold_capacity + 2,
                },
            ) {
                Ok(grown) => grown,
                Err(failure) => {
                    panic!("literal fixture growth refused: {:?}", failure.rejection)
                }
            };
            let mut owner = grown.owner;
            let roots = grown.roots;
            let base = owner.scan_binary_vheap(&roots).unwrap();
            let binary_base = RegionSetFragmentInstallVHeapBase {
                young_binary_words: base.young_words,
                old_binary_words: base.old_words,
            };
            let before = owner_projection_state(&owner);
            let prepared = prepare_module_literal_batch(
                &cohort,
                &[literal_index, literal_index],
                &domain.lease,
            );
            let commit = if refuse_before_swap {
                let (prepared, failure) = owner
                    .try_install_prepared_direct_module_literal_batch_inner(
                        &domain.lease,
                        prepared,
                        binary_base,
                        OwnedTermImportBatchFaultSelector::selected(
                            OwnedTermImportBatchFaultPoint::Copy(
                                fault.expect("the refusal case selects one precommit fault"),
                            ),
                        ),
                        |_| {},
                    )
                    .err()
                    .expect("the combined literal tail observes its selected precommit fault");
                assert!(!failure.retirement_incident);
                assert_eq!(prepared.len(), 2);
                assert_eq!(owner_projection_state(&owner), before);
                owner
                    .install_prepared_same_vm_module_literal_batch(
                        &domain.lease,
                        roots.clone(),
                        prepared,
                        binary_base,
                    )
                    .unwrap()
            } else {
                let commit = owner
                    .try_install_prepared_direct_module_literal_batch(
                        &domain.lease,
                        prepared,
                        binary_base,
                        |_| {},
                    )
                    .unwrap_or_else(|(_, failure)| panic!("combined literal refused: {failure:?}"))
                    .unwrap_or_else(|_| panic!("the reserved combined literal tail fits"));
                assert!(commit.rewritten_existing_roots.is_none());
                commit
            };
            assert!(!commit.retirement_incident);
            let after = owner_projection_state(&owner);
            if !refuse_before_swap {
                assert_eq!(after.base_address, before.base_address);
                assert_eq!(after.requested_bytes, before.requested_bytes);
                assert_eq!(
                    after.descriptor.young_len,
                    before.descriptor.young_len + [3, 2, 0, 5][literal_index]
                );
                assert_eq!(
                    after.descriptor.cold_len,
                    before.descriptor.cold_len + [2, 1, 1, 2][literal_index]
                );
                assert_eq!(
                    &after.descriptors[..before.descriptors.len()],
                    before.descriptors.as_ref()
                );
                let retained_words: Vec<_> = after
                    .direct_words
                    .iter()
                    .filter(|word| {
                        word.0 == DirectSpace::Old || word.1 < before.descriptor.young_len
                    })
                    .copied()
                    .collect();
                let initialized_before: Vec<_> = before
                    .direct_words
                    .iter()
                    .filter(|word| {
                        word.0 == DirectSpace::Old || word.1 < before.descriptor.young_len
                    })
                    .copied()
                    .collect();
                assert_eq!(retained_words, initialized_before);
            }
            let current_roots = if refuse_before_swap {
                commit
                    .rewritten_existing_roots
                    .as_deref()
                    .expect("the complete-root fallback returns rewritten roots")
            } else {
                roots.as_ref()
            };
            assert_eq!(current_roots.len(), roots.len());
            assert_eq!(current_roots[0], current_roots[1]);
            for root in current_roots.iter().copied() {
                owner.with_term_ref(&domain.lease, root, |_| ()).unwrap();
            }
            owner
                .with_term_ref(&domain.lease, current_roots[0], |tuple| {
                    assert_eq!(tuple.tuple_arity().unwrap(), Some(4));
                })
                .unwrap();
            assert_eq!(owner.scan_binary_vheap(current_roots).unwrap(), base);
            assert_eq!(
                commit.report.replacement_young_binary_words,
                base.young_words
            );
            assert_eq!(commit.report.replacement_old_binary_words, base.old_words);
            assert_eq!(commit.report.imported_young_binary_words, 0);
            assert_eq!(commit.exported_roots.len(), 2);
            assert_eq!(commit.exported_roots[0], commit.exported_roots[1]);
            owner.with_owner_term_ref(commit.exported_roots[0], |value| {
                if literal_index == 0 {
                    assert_eq!(value.tuple_arity().unwrap(), Some(2));
                    for index in 0..2 {
                        value.with_tuple_element(index, |map| {
                            assert!(matches!(map.external_descriptor().unwrap(),
                                Some(ResidentDescriptorView::FlatMap(map)) if map.pair_count == 0 && map.children.slots.is_empty()));
                        }).unwrap().unwrap();
                    }
                } else if literal_index == 1 {
                    let Some(ResidentDescriptorView::FlatMap(map)) = value.external_descriptor().unwrap() else {
                        panic!("the frozen nonempty map retains its Flat descriptor");
                    };
                    assert_eq!(map.pair_count, 1);
                    assert_eq!(map.children.slots[0], ExecutionWord::small(0).unwrap());
                    owner.with_owner_term_ref(map.children.slots[1], |list| {
                        list.with_cons(|head, tail| {
                            assert_eq!(head.as_small(), Some(0));
                            assert!(tail.is_nil());
                        }).unwrap().unwrap();
                    }).unwrap();
                } else {
                    let fun_word = if literal_index == 3 {
                        assert_eq!(value.tuple_arity().unwrap(), Some(2));
                        value.with_tuple_element(0, |map| {
                            let Some(ResidentDescriptorView::FlatMap(map)) = map.external_descriptor().unwrap() else {
                                panic!("the mixed literal retains its Flat map");
                            };
                            assert_eq!(map.pair_count, 1);
                            assert_eq!(map.children.slots[0], ExecutionWord::small(0).unwrap());
                            owner.with_owner_term_ref(map.children.slots[1], |list| {
                                list.with_cons(|head, tail| {
                                    assert_eq!(head.as_small(), Some(0));
                                    assert!(tail.is_nil());
                                }).unwrap().unwrap();
                            }).unwrap();
                        }).unwrap().unwrap();
                        value.tuple_element_word(1).unwrap().unwrap()
                    } else {
                        commit.exported_roots[0]
                    };
                    owner.with_owner_term_ref(fun_word, |fun| {
                        let Some(fun) = fun.fun_metadata().unwrap() else {
                            panic!("the literal retains its external fun descriptor");
                        };
                        assert_eq!(fun.kind, FunKind::External);
                        assert_eq!(fun.module.atom().as_str(), "maps");
                        assert_eq!(fun.function.atom().as_str(), "remove");
                        assert_eq!(fun.arity, 2);
                        assert_eq!(fun.environment_len, 0);
                        assert!(fun.creator.is_none());
                        assert!(fun.new_uniq.is_none());
                        assert_eq!(fun.fun_label, u32::MAX);
                        assert_eq!((fun.index, fun.old_index, fun.old_uniq), (0, 0, 0));
                    }).unwrap();
                }
            }).unwrap();
            owner.close();
        }
    }
    drop(cohort);

    // Exact object-start qualification includes scalar and binary descendants,
    // which are valid origins even though they are not term containers.
    let mixed = EtfTerm::Tuple(vec![
        EtfTerm::Float(erly_etf::EtfFloat::try_from(1.25).unwrap()),
        EtfTerm::Binary(vec![7; 80]),
    ]);
    let cohort = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&mixed)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let installed = owner
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([]),
            prepare_module_literal_batch(&cohort, &[0], &domain.lease),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let origins = owner.live_header().unwrap().literal_origins.len();
    assert_eq!(origins, 3);
    let detached = owner
        .detach_fragment_root_batch(&domain.lease, &installed.exported_roots)
        .expect("non-container literal origins remain valid on detach");
    assert_eq!(
        detached
            .report
            .literal_origin_metadata_requested_allocations,
        1
    );
    drop(detached);
    owner.close();
}

#[test]
fn activated_empty_map_import_reuses_its_exact_literal_alias() {
    let domain = Domain::new();
    let literal = EtfTerm::Map(Vec::new());
    // The unselected sibling gives the literal source a retained HAMT
    // cohort edge, which must retire inside the same selected terminal.
    let sibling = EtfTerm::Map(
        (0_u8..33)
            .map(|key| (EtfTerm::SmallInteger(key), EtfTerm::SmallInteger(key + 1)))
            .collect(),
    );
    let cohort = domain
        .lease
        .activate_module_literal_image(
            &[
                ModuleLiteralInput::etf(&literal),
                ModuleLiteralInput::etf(&sibling),
            ],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let fixture = binary_graph_fixture(&domain);
    let descriptor = LiveB5Source::open(&fixture.owner).unwrap().descriptor;
    let grown = match fixture.owner.grow_stopped(
        fixture.roots,
        B5Growth {
            young_capacity: descriptor.young_capacity,
            old_capacity: descriptor.old_capacity,
            cold_capacity: descriptor.cold_capacity + 4,
        },
    ) {
        Ok(grown) => grown,
        Err(failure) => panic!("fixture growth refused: {:?}", failure.rejection),
    };
    let mut owner = grown.owner;
    let roots = grown.roots;
    let base = owner.scan_binary_vheap(&roots).unwrap();
    let before = owner_projection_state(&owner);
    for fault in [
        FragmentHeapCopyFaultPoint::AfterPlanning,
        FragmentHeapCopyFaultPoint::BeforeFlatMapDestinationChildrenBox,
        FragmentHeapCopyFaultPoint::AfterImportedRecord(1),
        FragmentHeapCopyFaultPoint::AfterImportedSlot(1),
        FragmentHeapCopyFaultPoint::AfterCandidateValidation,
        FragmentHeapCopyFaultPoint::BeforeFinalMatch,
        FragmentHeapCopyFaultPoint::BeforeSwap,
    ] {
        assert!(
            owner
                .install_prepared_same_vm_module_literal_batch_with_fault(
                    &domain.lease,
                    roots.clone(),
                    prepare_module_literal_batch(&cohort, &[0, 0], &domain.lease),
                    RegionSetFragmentInstallVHeapBase {
                        young_binary_words: base.young_words,
                        old_binary_words: base.old_words
                    },
                    OwnedTermImportBatchFaultPoint::Copy(fault),
                )
                .is_err(),
            "empty-map import must refuse at {fault:?}"
        );
        assert_eq!(owner_projection_state(&owner), before);
    }
    let commit = owner
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            roots.clone(),
            prepare_module_literal_batch(&cohort, &[0, 0], &domain.lease),
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: base.young_words,
                old_binary_words: base.old_words,
            },
        )
        .unwrap();
    let after = owner_projection_state(&owner);
    assert_eq!(after.base_address, before.base_address);
    assert_eq!(after.requested_bytes, before.requested_bytes);
    assert_eq!(after.direct_words, before.direct_words);
    assert_eq!(after.descriptor.cold_len, before.descriptor.cold_len + 1);
    assert_eq!(
        &after.descriptors[..before.descriptors.len()],
        before.descriptors.as_ref()
    );
    assert_eq!(
        commit.rewritten_existing_roots.as_deref(),
        Some(roots.as_ref())
    );
    assert_eq!(commit.exported_roots.len(), 2);
    assert_eq!(commit.exported_roots[0], commit.exported_roots[1]);
    assert_eq!(
        commit.report.replacement_young_binary_words,
        base.young_words
    );
    assert_eq!(commit.report.replacement_old_binary_words, base.old_words);
    assert_eq!(commit.report.imported_young_binary_words, 0);
    assert!(
        matches!(after.descriptors.last(), Some(DescriptorProjectionState::FlatMap {
            pair_count: 0, order: FlatMapPhysicalOrder::CanonicalAtBuild, children, ..
        }) if children.is_empty())
    );
    let prepared = prepare_module_literal_batch(&cohort, &[0], &domain.lease);
    // Leave the admitted source as the final literal owner so the fault
    // observes retirement inside the selected installation terminal.
    drop(cohort);
    // Native execution checks the contained panic incident. Strict Miri
    // checks actual final-source release without its intentionally
    // forgotten panic payload triggering the interpreter's leak check.
    let faults = if cfg!(miri) {
        OwnedTermImportBatchFaultSelector::default()
    } else {
        OwnedTermImportBatchFaultSelector::selected(OwnedTermImportBatchFaultPoint::Copy(
            FragmentHeapCopyFaultPoint::PanicOnSourceRetirement,
        ))
    };
    let next = owner
        .install_prepared_same_vm_module_literal_batch_inner(
            &domain.lease,
            roots,
            prepared,
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: base.young_words,
                old_binary_words: base.old_words,
            },
            faults,
        )
        .unwrap();
    // The same activated literal origin preserves its existing alias.
    assert_eq!(next.exported_roots[0], commit.exported_roots[0]);
    assert_eq!(owner_projection_state(&owner), after);
    assert_eq!(next.retirement_incident, !cfg!(miri));
    for root in [commit.exported_roots[0], next.exported_roots[0]] {
        owner.with_owner_term_ref(root, |_| ()).unwrap();
    }
    owner.close();
}

#[test]
fn activated_module_literal_hamt_faults_retire_temporary_stores_atomically() {
    for fault in [
        FragmentHeapCopyFaultPoint::AfterPlanning,
        FragmentHeapCopyFaultPoint::AfterImportedRecord(1),
        FragmentHeapCopyFaultPoint::AfterImportedSlot(1),
        FragmentHeapCopyFaultPoint::AfterCandidateValidation,
        FragmentHeapCopyFaultPoint::BeforeFinalMatch,
        FragmentHeapCopyFaultPoint::BeforeSwap,
    ] {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let literal = EtfTerm::Map(
            (0_u8..33)
                .map(|key| {
                    (
                        EtfTerm::SmallInteger(key),
                        EtfTerm::Tuple(vec![EtfTerm::SmallInteger(key + 1)]),
                    )
                })
                .collect(),
        );
        let lifecycle_before = domain.lease.fragment_lifecycle_snapshot_for_test();
        let cohort = domain
            .lease
            .activate_module_literal_image(
                &[ModuleLiteralInput::etf(&literal)],
                module_literal_activation_identity(),
                |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
            )
            .unwrap();
        let prepared = prepare_module_literal_batch(&cohort, &[0], &domain.lease);

        let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let (existing_fragment, _) = fragments.sealed_tuple(&[41]);
        let installed = owner
            .install_fragment_root_batch(
                &domain.lease,
                Box::new([]),
                existing_fragment,
                1,
                RegionSetFragmentInstallVHeapBase::default(),
            )
            .unwrap();
        let existing = installed.exported_roots[0];
        let owner_before = owner_projection_state(&owner);
        let failure = owner
            .install_prepared_same_vm_module_literal_batch_with_fault(
                &domain.lease,
                Box::new([existing]),
                prepared,
                RegionSetFragmentInstallVHeapBase {
                    young_binary_words: 7,
                    old_binary_words: 11,
                },
                OwnedTermImportBatchFaultPoint::Copy(fault),
            )
            .unwrap_err();
        assert_eq!(
            failure.rejection,
            RegionSetFragmentInstallRejection::PreparationPanicked
        );
        assert!(!failure.retirement_incident);
        assert_eq!(owner_projection_state(&owner), owner_before);
        owner
            .with_term_ref(&domain.lease, existing, |term| {
                assert_eq!(term.tuple_arity().unwrap(), Some(1));
            })
            .unwrap();
        let retained = domain.lease.fragment_lifecycle_snapshot_for_test();
        assert_eq!(
            retained.live_registrations,
            lifecycle_before.live_registrations + 1
        );
        drop(cohort);
        let retired = domain.lease.fragment_lifecycle_snapshot_for_test();
        assert_eq!(
            retired.live_registrations,
            lifecycle_before.live_registrations
        );
        assert_eq!(retired.retirements, lifecycle_before.retirements + 1);
        owner.close();
    }
}

#[test]
fn production_same_vm_owned_binary_install_preserves_shared_source_and_vheap() {
    use core::convert::Infallible;

    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let bytes: Arc<[u8]> = Arc::from(vec![0x4d; 65]);
    let mut terms = fragments
        .sealed_leased_binary(
            BinaryStorage::ordinary(Arc::clone(&bytes)),
            ObjectKind::Binary,
            520,
            0,
            1,
        )
        .into_owned_roots()
        .unwrap()
        .into_terms();
    let owned = terms.next().unwrap();
    assert!(terms.next().is_none());
    let surviving = owned.clone();
    assert_eq!(Arc::strong_count(&bytes), 2);

    let base = RegionSetFragmentInstallVHeapBase {
        young_binary_words: 11,
        old_binary_words: usize::MAX,
    };
    let mut first = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let first_commit = first
        .install_prepared_same_vm_owned_term(
            &domain.lease,
            Box::new([]),
            owned
                .prepare_same_vm_process_install(|_| -> Result<AtomIndex, Infallible> {
                    unreachable!("a shared root never resolves an atom")
                })
                .unwrap(),
            base,
        )
        .unwrap();
    let imported_words = 65 / BEAM_WORD_BYTES;
    assert_eq!(
        first_commit.report.replacement_young_binary_words,
        base.young_binary_words + imported_words
    );
    assert_eq!(
        first_commit.report.replacement_old_binary_words,
        base.old_binary_words
    );
    assert_eq!(
        first_commit.report.imported_young_binary_words,
        imported_words
    );
    assert_eq!(first_commit.report.imported_young_binary_leases, 1);
    assert_eq!(
        first
            .scan_binary_vheap(&[first_commit.exported_root])
            .unwrap(),
        B5BinaryVHeapScan {
            young_words: imported_words,
            old_words: 0,
            young_leases: 1,
            old_leases: 0,
        }
    );
    assert_eq!(Arc::strong_count(&bytes), 3);

    let mut second = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let second_commit = second
        .install_prepared_same_vm_owned_term(
            &domain.lease,
            Box::new([]),
            surviving
                .prepare_same_vm_process_install(|_| -> Result<AtomIndex, Infallible> {
                    unreachable!("a shared root never resolves an atom")
                })
                .unwrap(),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    assert_eq!(
        second_commit.report.imported_young_binary_words,
        imported_words
    );
    assert_eq!(second_commit.report.imported_young_binary_leases, 1);
    assert_eq!(Arc::strong_count(&bytes), 3);

    first.close();
    assert_eq!(Arc::strong_count(&bytes), 2);
    second.close();
    assert_eq!(Arc::strong_count(&bytes), 1);
}

#[test]
fn production_same_vm_owned_binary_cohort_retires_source_and_output_fault_rolls_back() {
    use core::convert::Infallible;

    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let bytes: Arc<[u8]> = Arc::from(vec![0x71; 65]);
    let source_before = fragments.fragment_domain.lifecycle_snapshot();
    let terms = fragments
        .sealed_leased_binary(
            BinaryStorage::ordinary(Arc::clone(&bytes)),
            ObjectKind::Binary,
            520,
            0,
            2,
        )
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .collect::<Vec<_>>();
    let cohort = OwnedTermCohort::new(terms).unwrap();
    let prepared = cohort
        .prepare_same_vm_process_cohort_install(|_| -> Result<AtomIndex, Infallible> {
            unreachable!("a shared root never resolves an atom")
        })
        .unwrap();
    let mut receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let base = RegionSetFragmentInstallVHeapBase {
        young_binary_words: 17,
        old_binary_words: usize::MAX,
    };
    let commit = receiver
        .install_prepared_same_vm_owned_term_cohort(&domain.lease, Box::new([]), prepared, base)
        .unwrap();
    let imported_words = 65 / BEAM_WORD_BYTES;
    assert_eq!(commit.exported_roots.len(), 2);
    assert_eq!(commit.exported_roots[0], commit.exported_roots[1]);
    assert_eq!(commit.report.imported_young_binary_words, imported_words);
    assert_eq!(commit.report.imported_young_binary_leases, 1);
    assert_eq!(
        commit.report.replacement_young_binary_words,
        base.young_binary_words + imported_words
    );
    assert_eq!(
        commit.report.replacement_old_binary_words,
        base.old_binary_words
    );
    assert_eq!(
        fragments.fragment_domain.lifecycle_snapshot().retirements,
        source_before.retirements + 1
    );
    assert_eq!(Arc::strong_count(&bytes), 2);
    receiver.close();
    assert_eq!(Arc::strong_count(&bytes), 1);

    let fault_bytes: Arc<[u8]> = Arc::from(vec![0x72; 65]);
    let mut terms = fragments
        .sealed_leased_binary(
            BinaryStorage::ordinary(Arc::clone(&fault_bytes)),
            ObjectKind::BitBinary,
            513,
            7,
            2,
        )
        .into_owned_roots()
        .unwrap()
        .into_terms();
    let survivor = terms.next().unwrap();
    let cohort = OwnedTermCohort::new(vec![survivor.clone(), terms.next().unwrap()]).unwrap();
    assert!(terms.next().is_none());
    let prepared = cohort
        .prepare_same_vm_process_cohort_install(|_| -> Result<AtomIndex, Infallible> {
            unreachable!("a shared root never resolves an atom")
        })
        .unwrap();
    let mut rejected_receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let receiver_before = owner_projection_state(&rejected_receiver);
    let lifecycle_before = fragments.fragment_domain.lifecycle_snapshot();
    arm_exact_box_overcapacity_fault();
    let failure = rejected_receiver
        .install_prepared_same_vm_owned_term_cohort(
            &domain.lease,
            Box::new([ExecutionWord::nil()]),
            prepared,
            base,
        )
        .unwrap_err();
    assert_eq!(
        failure.rejection,
        RegionSetFragmentInstallRejection::AllocationFailure
    );
    assert!(!failure.retirement_incident);
    assert_eq!(owner_projection_state(&rejected_receiver), receiver_before);
    assert_eq!(
        fragments.fragment_domain.lifecycle_snapshot().retirements,
        lifecycle_before.retirements
    );
    assert_eq!(Arc::strong_count(&fault_bytes), 2);
    drop(survivor);
    assert_eq!(
        fragments.fragment_domain.lifecycle_snapshot().retirements,
        lifecycle_before.retirements + 1
    );
    assert_eq!(Arc::strong_count(&fault_bytes), 1);
    rejected_receiver.close();
}

#[test]
fn ordinary_owned_inbox_fit_preserves_roots_aliases_and_refused_source() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let (fragment, _) = fragments.sealed_two_root_alias_graph();
    let terms = fragment
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .collect::<Vec<_>>();
    let mut owned = Some(vec![terms[0].clone(), terms[0].clone(), terms[1].clone()]);
    let original_seat = owned.as_ref().unwrap().as_ptr();
    let mut empty = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let empty_before = owner_projection_state(&empty);
    assert!(
        empty
            .try_install_same_vm_owned_term_import_batch(
                &domain.lease,
                &mut owned,
                |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                RegionSetFragmentInstallVHeapBase::default(),
            )
            .unwrap()
            .unwrap()
            .is_none()
    );
    assert_eq!(owned.as_ref().unwrap().as_ptr(), original_seat);
    assert_eq!(owner_projection_state(&empty), empty_before);
    empty.close();

    let fixture = binary_graph_fixture(&domain);
    let descriptor = LiveB5Source::open(&fixture.owner).unwrap().descriptor;
    let grown = fixture
        .owner
        .grow_stopped(
            fixture.roots,
            B5Growth {
                young_capacity: descriptor.young_capacity + 32,
                old_capacity: descriptor.old_capacity,
                cold_capacity: descriptor.cold_capacity,
            },
        )
        .unwrap_or_else(|_| panic!("the original fixture grows"));
    let mut owner = grown.owner;
    let roots = grown.roots;
    let identity = owner.root_scan_identity(&domain.lease).unwrap();
    let before = owner_projection_state(&owner);
    let totals = owner.scan_binary_vheap(&roots).unwrap();
    let base = RegionSetFragmentInstallVHeapBase {
        young_binary_words: totals.young_words,
        old_binary_words: totals.old_words,
    };
    let failure = owner
        .try_install_same_vm_owned_term_import_batch_inner(
            &domain.lease,
            &mut owned,
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            base,
            OwnedTermImportBatchFaultSelector::selected(OwnedTermImportBatchFaultPoint::Copy(
                FragmentHeapCopyFaultPoint::BeforeSwap,
            )),
        )
        .unwrap()
        .unwrap_err();
    assert_eq!(
        failure.rejection,
        RegionSetFragmentInstallRejection::PreparationPanicked
    );
    assert_eq!(owned.as_ref().unwrap().as_ptr(), original_seat);
    assert_eq!(owner_projection_state(&owner), before);
    let commit = owner
        .try_install_same_vm_owned_term_import_batch(
            &domain.lease,
            &mut owned,
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            base,
        )
        .unwrap()
        .unwrap()
        .expect("the complete ordinary alias graph fits");
    assert!(owned.is_none());
    assert!(commit.rewritten_existing_roots.is_none());
    assert!(
        owner
            .root_scan_identity(&domain.lease)
            .unwrap()
            .same_publication(&identity)
    );
    for root in roots.iter().copied() {
        owner.shallow_validate_root_word(&identity, root).unwrap();
    }
    assert_eq!(commit.exported_roots[0], commit.exported_roots[1]);
    assert_ne!(commit.exported_roots[0], commit.exported_roots[2]);
    assert_eq!(commit.report.imported_allocation_words, 4);
    assert_eq!(
        commit.report.replacement_young_binary_words,
        base.young_binary_words
    );
    assert_eq!(
        commit.report.replacement_old_binary_words,
        base.old_binary_words
    );
    owner.close();
}

#[test]
fn production_owned_import_batch_commits_distinct_backings_and_same_backing_alias_once() {
    use core::convert::Infallible;

    let domain = Domain::new();
    // A zero-source root export is a typed refusal, whereas a public
    // all-inline owned batch publishes without physical object backing.
    let empty = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let before = owner_projection_state(&empty);
    let base = RegionSetFragmentInstallVHeapBase {
        young_binary_words: 41,
        old_binary_words: 43,
    };
    let refusal = match empty.install_multi_fragment_copy_inner(
        &domain.lease,
        Box::new([]),
        Vec::new(),
        0,
        base,
        &OwnedTermImportBatchFaultSelector::default(),
    ) {
        Err(failure) => failure,
        Ok(_) => panic!("zero-source root export must refuse"),
    };
    assert_eq!(refusal.rejection, FragmentHeapCopyRejection::InvalidRoot);
    assert!(refusal.retirement_incident.is_none());
    let mut empty = refusal.owner;
    assert_eq!(owner_projection_state(&empty), before);
    let inline = OwnedTerm::prepare_same_vm_process_import_batch(
        vec![OwnedTerm::portable_small(37).unwrap()],
        |_| -> Result<AtomIndex, Infallible> { unreachable!() },
    )
    .unwrap();
    let inline = empty
        .install_prepared_same_vm_owned_term_import_batch(&domain.lease, Box::new([]), inline, base)
        .unwrap();
    assert_eq!(
        inline.exported_roots.as_ref(),
        [ExecutionWord::small(37).unwrap()]
    );
    assert!(inline.rewritten_existing_roots.is_none());
    assert_eq!(inline.report.replacement_young_binary_words, 41);
    assert_eq!(inline.report.replacement_old_binary_words, 43);
    assert!(!inline.retirement_incident);
    assert_eq!(owner_projection_state(&empty), before);
    empty.close();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let (existing_fragment, _) = fragments.sealed_two_root_alias_graph();
    let existing_transit = owner
        .prepare_fragment_heap_copy_transit(&domain.lease, existing_fragment)
        .unwrap();
    let existing = owner
        .install_fragment_copy(&domain.lease, Box::new([]), existing_transit)
        .unwrap_or_else(|_| panic!("direct destination roots must install"));
    let mut receiver = existing.owner;
    let stale_existing = existing.exported_roots.clone();

    let first_bytes: Arc<[u8]> = Arc::from(vec![0x81; 65]);
    let second_bytes: Arc<[u8]> = Arc::from(vec![0x82; 65]);
    let mut first_terms = fragments
        .sealed_leased_binary(
            BinaryStorage::ordinary(Arc::clone(&first_bytes)),
            ObjectKind::Binary,
            520,
            0,
            1,
        )
        .into_owned_roots()
        .unwrap()
        .into_terms();
    let first = first_terms.next().unwrap();
    assert!(first_terms.next().is_none());
    let first_survivor = first.clone();
    let first_alias = first.clone();
    let mut second_terms = fragments
        .sealed_leased_binary(
            BinaryStorage::ordinary(Arc::clone(&second_bytes)),
            ObjectKind::BitBinary,
            513,
            7,
            1,
        )
        .into_owned_roots()
        .unwrap()
        .into_terms();
    let second = second_terms.next().unwrap();
    assert!(second_terms.next().is_none());
    let second_survivor = second.clone();
    let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
        vec![
            first,
            second,
            first_alias,
            OwnedTerm::portable_small(37).unwrap(),
        ],
        |_| -> Result<AtomIndex, Infallible> {
            unreachable!("the fixture contains no portable atom")
        },
    )
    .unwrap();
    let base = RegionSetFragmentInstallVHeapBase {
        young_binary_words: 19,
        old_binary_words: usize::MAX,
    };
    let commit = receiver
        .install_prepared_same_vm_owned_term_import_batch(
            &domain.lease,
            existing.exported_roots,
            prepared,
            base,
        )
        .unwrap();
    assert_eq!(commit.exported_roots.len(), 4);
    assert_eq!(commit.exported_roots[0], commit.exported_roots[2]);
    assert_ne!(commit.exported_roots[0], commit.exported_roots[1]);
    assert_eq!(
        commit.exported_roots[3].decode().unwrap(),
        DecodedExecutionWord::Small(37)
    );
    assert_eq!(commit.report.exported_roots, 3);
    assert_eq!(commit.report.imported_young_binary_leases, 2);
    assert_eq!(
        commit.report.imported_young_binary_words,
        2 * (65 / BEAM_WORD_BYTES)
    );
    assert_eq!(
        commit.report.replacement_young_binary_words,
        base.young_binary_words + 2 * (65 / BEAM_WORD_BYTES)
    );
    assert_eq!(
        commit.report.replacement_old_binary_words,
        base.old_binary_words
    );
    let rewritten = commit.rewritten_existing_roots.as_ref().unwrap();
    assert_eq!(rewritten.len(), 2);
    let identity = receiver.root_scan_identity(&domain.lease).unwrap();
    for root in rewritten.iter().copied() {
        receiver
            .shallow_validate_root_word(&identity, root)
            .unwrap();
    }
    for root in stale_existing {
        assert!(
            receiver
                .shallow_validate_root_word(&identity, root)
                .is_err()
        );
    }
    assert_eq!(Arc::strong_count(&first_bytes), 3);
    assert_eq!(Arc::strong_count(&second_bytes), 3);
    receiver.close();
    assert_eq!(Arc::strong_count(&first_bytes), 2);
    assert_eq!(Arc::strong_count(&second_bytes), 2);

    let mut first_receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
    first_receiver
        .install_prepared_same_vm_owned_term(
            &domain.lease,
            Box::new([]),
            first_survivor
                .prepare_same_vm_process_install(|_| -> Result<AtomIndex, Infallible> {
                    unreachable!("a shared root never resolves an atom")
                })
                .unwrap(),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let mut second_receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
    second_receiver
        .install_prepared_same_vm_owned_term(
            &domain.lease,
            Box::new([]),
            second_survivor
                .prepare_same_vm_process_install(|_| -> Result<AtomIndex, Infallible> {
                    unreachable!("a shared root never resolves an atom")
                })
                .unwrap(),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    first_receiver.close();
    second_receiver.close();
    assert_eq!(Arc::strong_count(&first_bytes), 1);
    assert_eq!(Arc::strong_count(&second_bytes), 1);
}

#[test]
fn production_owned_import_batch_faults_retire_every_source_before_publication() {
    use core::convert::Infallible;

    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let (existing_fragment, _) = fragments.sealed_two_root_alias_graph();
    let existing_transit = owner
        .prepare_fragment_heap_copy_transit(&domain.lease, existing_fragment)
        .unwrap();
    let existing = owner
        .install_fragment_copy(&domain.lease, Box::new([]), existing_transit)
        .unwrap_or_else(|_| panic!("direct destination roots must install"));
    let mut receiver = existing.owner;
    let existing_roots = existing.exported_roots;
    let base = RegionSetFragmentInstallVHeapBase {
        young_binary_words: 43,
        old_binary_words: usize::MAX,
    };
    let faults = [
        OwnedTermImportBatchFaultPoint::BeforeOutputScratch,
        OwnedTermImportBatchFaultPoint::BeforeSourceTransitScratch,
        OwnedTermImportBatchFaultPoint::BeforeSourceAdmission(2),
        OwnedTermImportBatchFaultPoint::AfterSourcePlan(1),
        OwnedTermImportBatchFaultPoint::AfterSourcePlan(2),
        OwnedTermImportBatchFaultPoint::AfterCumulativeLayout,
        OwnedTermImportBatchFaultPoint::Copy(FragmentHeapCopyFaultPoint::AfterExportedRoot(2)),
        OwnedTermImportBatchFaultPoint::Copy(FragmentHeapCopyFaultPoint::AfterCandidateValidation),
        OwnedTermImportBatchFaultPoint::Copy(FragmentHeapCopyFaultPoint::BeforeFinalMatch),
        OwnedTermImportBatchFaultPoint::Copy(FragmentHeapCopyFaultPoint::BeforeSwap),
    ];

    for (fault_index, fault) in faults.into_iter().enumerate() {
        let first_bytes: Arc<[u8]> = Arc::from(vec![0x91; 65]);
        let second_bytes: Arc<[u8]> = Arc::from(vec![0x92; 65]);
        let first = fragments
            .sealed_leased_binary(
                BinaryStorage::ordinary(Arc::clone(&first_bytes)),
                ObjectKind::Binary,
                520,
                0,
                1,
            )
            .into_owned_roots()
            .unwrap()
            .into_terms()
            .next()
            .unwrap();
        let second = fragments
            .sealed_leased_binary(
                BinaryStorage::ordinary(Arc::clone(&second_bytes)),
                ObjectKind::BitBinary,
                513,
                7,
                1,
            )
            .into_owned_roots()
            .unwrap()
            .into_terms()
            .next()
            .unwrap();
        let first_survivor = first.clone();
        let second_survivor = second.clone();
        let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
            vec![first, second],
            |_| -> Result<AtomIndex, Infallible> {
                unreachable!("the fixture contains no portable atom")
            },
        )
        .unwrap();
        let owner_before = owner_projection_state(&receiver);
        let roots_before = existing_roots.clone();
        let lifecycle_before = fragments.fragment_domain.lifecycle_snapshot();
        let failure = match receiver.install_prepared_same_vm_owned_term_import_batch_with_fault(
            &domain.lease,
            existing_roots.clone(),
            prepared,
            base,
            fault,
        ) {
            Ok(_) => panic!("fault row {fault_index} committed unexpectedly: {fault:?}"),
            Err(failure) => failure,
        };
        assert!(matches!(
            failure.rejection,
            RegionSetFragmentInstallRejection::AllocationFailure
                | RegionSetFragmentInstallRejection::PreparationPanicked
        ));
        assert_eq!(
            owner_projection_state(&receiver),
            owner_before,
            "fault row {fault_index} changed the destination owner"
        );
        assert_eq!(existing_roots, roots_before);
        let lifecycle_after = fragments.fragment_domain.lifecycle_snapshot();
        assert_eq!(
            lifecycle_after.retirements, lifecycle_before.retirements,
            "fault row {fault_index} retired a surviving source backing"
        );
        assert_eq!(
            lifecycle_after.live_registrations,
            lifecycle_before.live_registrations
        );
        assert_eq!(
            lifecycle_after.live_backing_requested_bytes,
            lifecycle_before.live_backing_requested_bytes
        );
        assert_eq!(
            lifecycle_after.live_manifest_retained_binary_bytes,
            lifecycle_before.live_manifest_retained_binary_bytes
        );
        assert_eq!(Arc::strong_count(&first_bytes), 2);
        assert_eq!(Arc::strong_count(&second_bytes), 2);
        drop((first_survivor, second_survivor));
        assert_eq!(Arc::strong_count(&first_bytes), 1);
        assert_eq!(Arc::strong_count(&second_bytes), 1);
    }

    let projection_before_portable = owner_projection_state(&receiver);
    let portable = OwnedTerm::prepare_same_vm_process_import_batch(
        vec![
            OwnedTerm::portable_small(7).unwrap(),
            OwnedTerm::portable_nil(),
        ],
        |_| -> Result<AtomIndex, Infallible> { unreachable!("small and nil do not resolve atoms") },
    )
    .unwrap();
    let portable_commit = receiver
        .install_prepared_same_vm_owned_term_import_batch(
            &domain.lease,
            existing_roots.clone(),
            portable,
            base,
        )
        .unwrap();
    assert!(portable_commit.rewritten_existing_roots.is_none());
    assert_eq!(portable_commit.report.exported_roots, 0);
    assert_eq!(portable_commit.report.replacement_young_binary_words, 43);
    assert_eq!(
        portable_commit.report.replacement_old_binary_words,
        usize::MAX
    );
    assert_eq!(
        portable_commit.exported_roots[0].decode().unwrap(),
        DecodedExecutionWord::Small(7)
    );
    assert_eq!(
        portable_commit.exported_roots[1].decode().unwrap(),
        DecodedExecutionWord::Nil
    );
    assert_eq!(
        owner_projection_state(&receiver),
        projection_before_portable
    );

    let hostile_first = fragments
        .sealed_tuple(&[71])
        .0
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let hostile_second = fragments
        .sealed_tuple(&[72])
        .0
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let hostile_lifecycle_before = fragments.fragment_domain.lifecycle_snapshot();
    let hostile = OwnedTerm::prepare_same_vm_process_import_batch(
        vec![hostile_first, hostile_second],
        |_| -> Result<AtomIndex, Infallible> {
            unreachable!("the fixture contains no portable atom")
        },
    )
    .unwrap();
    let hostile_commit = receiver
        .install_prepared_same_vm_owned_term_import_batch_with_fault(
            &domain.lease,
            existing_roots,
            hostile,
            base,
            OwnedTermImportBatchFaultPoint::Copy(
                FragmentHeapCopyFaultPoint::PanicOnSourceRetirement,
            ),
        )
        .unwrap();
    assert!(hostile_commit.retirement_incident);
    assert_eq!(
        fragments.fragment_domain.lifecycle_snapshot().retirements,
        hostile_lifecycle_before.retirements + 2
    );
    receiver.close();
}

fn atom(name: &str) -> AtomIndex {
    AtomIndex::pack(
        Atom::from_utf8(name.as_bytes()).expect("valid test atom"),
        0,
        0,
    )
}

fn big_int(sign: ResidentBigIntSign, limbs: &[u64]) -> ResidentDescriptorInput {
    ResidentDescriptorInput::BigInt(
        ResidentBigIntDescriptor::new(sign, limbs.to_vec().into_boxed_slice()).unwrap(),
    )
}

fn float(value: f64) -> ResidentDescriptorInput {
    ResidentDescriptorInput::Float(ResidentFloatDescriptor::new(value).unwrap())
}

fn reference(domain: &Domain, ids: [u32; 3]) -> ResidentDescriptorInput {
    ResidentDescriptorInput::Ref(ResidentRefDescriptor {
        identity: domain.vm.mint_ref(ids).unwrap(),
    })
}

fn magic_reference(domain: &Domain, ids: [u32; 3]) -> ResidentDescriptorInput {
    magic_reference_input(
        domain.vm.mint_ref(ids).unwrap(),
        MagicPayload::new(Arc::new(0x84_u64)),
    )
}

fn magic_reference_input(identity: Ref, payload: MagicPayload) -> ResidentDescriptorInput {
    ResidentDescriptorInput::MagicRef(ContainedMagicRefDescriptor::new(identity, payload))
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
        hamt_descriptors: Box::new([]),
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
        hamt_descriptors: Box::new([]),
        descriptor_capacity,
    }
}

fn pid(domain: &Domain, id: u32, serial: u32) -> ResidentDescriptorInput {
    ResidentDescriptorInput::Pid(ResidentPidDescriptor {
        identity: domain.vm.mint_pid(id, serial).unwrap(),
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
        kind: FunKind::Local,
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
        kind: FunKind::External,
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
            hamt_descriptors: Box::new([]),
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

fn flat_map(pair_count: usize) -> ResidentDescriptorInput {
    let children = vec![nil_word(); pair_count * 2].into_boxed_slice();
    ResidentDescriptorInput::FlatMap(
        ResidentFlatMapDescriptor::new(
            pair_count,
            FlatMapPhysicalOrder::CanonicalAtBuild,
            children,
        )
        .unwrap(),
    )
}

fn native_record(field_count: usize) -> ResidentDescriptorInput {
    let field_names = (0..field_count)
        .map(|index| atom(&format!("field_{index}")))
        .collect::<Vec<_>>()
        .into_boxed_slice();
    let children = vec![nil_word(); field_count].into_boxed_slice();
    ResidentDescriptorInput::NativeRecord(
        ResidentNativeRecordDescriptor::new(
            atom("module"),
            atom("record"),
            true,
            field_names,
            children,
        )
        .unwrap(),
    )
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

fn fragment_persistent_store(
    domain: &Domain,
    fragments: &HamtFragmentDomain,
) -> (Arc<PersistentMapStore>, Weak<()>) {
    let (key, backing_probe) = fragments.tuple_root(&[1, 2, 3]);
    let store = PersistentMapStore::from_hamt_pairs_last_wins(
        domain.vm.clone(),
        vec![(key, persistent_small(10))],
    )
    .unwrap();
    (Arc::new(store), backing_probe)
}

fn hamt_descriptor_for_store(
    store: &Arc<PersistentMapStore>,
    slot_index: usize,
) -> FreshHamtDescriptorInput {
    FreshHamtDescriptorInput {
        slot_index,
        descriptor: Some(
            HamtDescriptor::fresh(Arc::clone(store))
                .expect("a test Store has valid semantic topology"),
        ),
    }
}

fn hamt_descriptor_for_store_generation(
    store: &Arc<PersistentMapStore>,
    slot_index: usize,
    generation: BinaryLeaseGeneration,
) -> FreshHamtDescriptorInput {
    FreshHamtDescriptorInput {
        slot_index,
        descriptor: Some(HamtDescriptor::with_generation_for_test(
            Arc::clone(store),
            generation,
        )),
    }
}

fn hamt_descriptor(domain: &Domain, slot_index: usize) -> FreshHamtDescriptorInput {
    hamt_descriptor_for_store(&persistent_store(domain), slot_index)
}

fn hybrid_hamt_descriptor_for_origin(
    domain: &Domain,
    slot_index: usize,
    one_based_origin_slot: u32,
) -> FreshHamtDescriptorInput {
    hybrid_hamt_descriptor_for_origin_pair(domain, slot_index, one_based_origin_slot, 8)
}

fn hybrid_hamt_descriptor_for_origin_pair(
    domain: &Domain,
    slot_index: usize,
    one_based_origin_slot: u32,
    overlay_key: i64,
) -> FreshHamtDescriptorInput {
    let store = persistent_store(domain);
    let hash = store
        .map_update_hash_for_test(&persistent_small(overlay_key))
        .unwrap();
    hybrid_hamt_descriptor_for_store_origin_hash(store, slot_index, one_based_origin_slot, hash)
}

fn hybrid_hamt_descriptor_for_store_origin_hash(
    store: Arc<PersistentMapStore>,
    slot_index: usize,
    one_based_origin_slot: u32,
    hash: u64,
) -> FreshHamtDescriptorInput {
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

    let token = |offset| ResidentMapOriginToken {
        word: ExecutionWord::external(ExternalKind::Boxed, one_based_origin_slot, offset).unwrap(),
        generation: DescriptorSlotGeneration::INITIAL,
    };
    let origins = match ResidentMapOriginOverlay::empty().map.insert(
        MapKeyHash64::from_raw(hash),
        token(ResidentMapOriginDescriptor::KEY_OFFSET),
        token(ResidentMapOriginDescriptor::VALUE_OFFSET),
        InsertPolicy::Put,
        &TokenSemantics,
        &mut (),
        &TokenIdentity,
    ) {
        Ok(mutation) => Arc::new(ResidentMapOriginOverlay::hybrid_for_test(mutation.map)),
        Err(_) => panic!("the all-family Hybrid overlay must insert"),
    };
    let forest = Arc::new(PersistentSemanticForest::from_store(Arc::clone(&store)).unwrap());
    FreshHamtDescriptorInput {
        slot_index,
        descriptor: Some(HamtDescriptor::relocated(
            store,
            HamtSemanticAuthority::Hybrid {
                plan: Arc::clone(forest.semantic_plan()),
            },
            origins,
            BinaryLeaseGeneration::Young,
        )),
    }
}

fn hamt_only_input(
    store: &Arc<PersistentMapStore>,
    descriptor_count: usize,
    descriptor_capacity: usize,
) -> FreshB5Input {
    FreshB5Input {
        young: FreshDirectInput::empty(),
        old: FreshDirectInput::empty(),
        resident_descriptors: Box::new([]),
        hamt_descriptors: (0..descriptor_count)
            .map(|slot_index| hamt_descriptor_for_store(store, slot_index))
            .collect::<Vec<_>>()
            .into_boxed_slice(),
        descriptor_capacity,
    }
}

fn inhabited_input() -> FreshB5Input {
    FreshB5Input {
        young: direct_input(2, DirectStartShape::Boxed),
        old: direct_input(2, DirectStartShape::Cons),
        resident_descriptors: vec![Some(flat_map(2)), Some(native_record(2))].into_boxed_slice(),
        hamt_descriptors: Box::new([]),
        descriptor_capacity: 2,
    }
}

fn all_admitted_input(domain: &Domain) -> FreshB5Input {
    let mut young = direct_input_with_capacity(4, 6, DirectStartShape::Boxed);
    append_direct_object(&mut young, inline_binary_words(ObjectKind::Binary, 0, &[]));
    young.capacity = 9;
    FreshB5Input {
        young,
        old: direct_input_with_capacity(2, 4, DirectStartShape::Cons),
        resident_descriptors: vec![
            Some(big_int(ResidentBigIntSign::Negative, &[0x1234, 0x5678])),
            Some(float(42.25)),
            Some(reference(domain, [7, 8, 9])),
            Some(magic_reference(domain, [10, 11, 12])),
            Some(fun(domain, vec![nil_word(), nil_word()].into_boxed_slice())),
            Some(port(domain, 13)),
            Some(ordinary_resource()),
            Some(pid(domain, 17, 19)),
            Some(flat_map(2)),
            Some(binary_lease(
                BinaryLeaseGeneration::Young,
                Arc::from(vec![0x5a; 1024]),
            )),
            Some(ResidentDescriptorInput::MapOrigin(
                ResidentMapOriginDescriptor::new([
                    ExecutionWord::small(8).unwrap(),
                    ExecutionWord::small(80).unwrap(),
                ]),
            )),
            Some(ResidentDescriptorInput::MatchContext(
                ResidentMatchContextDescriptor::new(nil_word(), 0, 0).unwrap(),
            )),
            Some(native_record(2)),
        ]
        .into_boxed_slice(),
        hamt_descriptors: vec![hybrid_hamt_descriptor_for_origin(domain, 9, 12)].into_boxed_slice(),
        descriptor_capacity: 14,
    }
}

const RELOCATION_GROWTH: B5Growth = B5Growth {
    young_capacity: 9,
    old_capacity: 7,
    cold_capacity: 5,
};

const ALL_ADMITTED_GROWTH: B5Growth = B5Growth {
    young_capacity: 13,
    old_capacity: 8,
    cold_capacity: 14,
};

fn external_word(one_based_slot: u32) -> ExecutionWord {
    ExecutionWord::external(ExternalKind::Boxed, one_based_slot, 0).unwrap()
}

#[test]
fn lexical_numeric_and_callable_projections_are_scalar_and_otp_compatible() {
    let domain = Domain::new();
    let mut overflow_limbs = vec![0_u64; 17];
    overflow_limbs[16] = 1;
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(float(-0.0)),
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
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 6,
        },
    )
    .unwrap();

    owner
        .with_term_ref(&domain.lease, external_word(1), |term| {
            assert_eq!(
                term.exact_f64().unwrap().map(f64::to_bits),
                Some((-0.0_f64).to_bits())
            );
            assert_eq!(term.fconv_f64().unwrap(), LexicalFconvF64::Value(-0.0));
        })
        .unwrap();
    owner
        .with_term_ref(&domain.lease, external_word(2), |term| {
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
        .with_term_ref(&domain.lease, external_word(3), |term| {
            assert_eq!(term.fconv_f64().unwrap(), LexicalFconvF64::Badarith);
        })
        .unwrap();
    owner
        .with_term_ref(&domain.lease, external_word(4), |term| {
            assert_eq!(
                term.function_arity_argument().unwrap(),
                LexicalFunctionArityArgument::Invalid
            );
        })
        .unwrap();
    owner
        .with_term_ref(&domain.lease, external_word(5), |term| {
            assert_eq!(term.callable_arity().unwrap(), Some(2));
            assert_eq!(term.exact_f64().unwrap(), None);
        })
        .unwrap();
    owner
        .with_term_ref(&domain.lease, external_word(6), |term| {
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
            hamt_descriptors: Box::new([]),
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
    let left_tuple = append_direct_object(
        &mut young,
        [
            ObjectStorageWord::header(ObjectKind::Tuple, 2).unwrap(),
            ObjectStorageWord::execution(external_word(2)),
            ObjectStorageWord::execution(external_word(5)),
        ],
    );
    let right_tuple = append_direct_object(
        &mut young,
        [
            ObjectStorageWord::header(ObjectKind::Tuple, 2).unwrap(),
            ObjectStorageWord::execution(external_word(4)),
            ObjectStorageWord::execution(external_word(6)),
        ],
    );
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young,
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(float(1.0)),
                flat(small, small),
                flat(external_word(1), external_word(1)),
                flat(small, external_word(1)),
                flat(external_word(2), small),
                flat(external_word(4), small),
            ]
            .into_boxed_slice(),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 6,
        },
    )
    .unwrap();
    for (left, right, expected) in [(2, 3, false), (2, 4, true), (5, 6, false)] {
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
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![Some(float(9_007_199_254_740_992.0))].into_boxed_slice(),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 1,
        },
    )
    .unwrap();
    for (integer, expected) in [
        (9_007_199_254_740_992, true),
        (9_007_199_254_740_993, false),
    ] {
        owner
            .with_owner_term_ref_pair(
                ExecutionWord::small(integer).unwrap(),
                external_word(1),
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
    let build_owner = RegionSetOwner::build;
    let numeric_owner = build_owner(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![Some(float(1.0))].into_boxed_slice(),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 1,
        },
    )
    .unwrap();
    numeric_owner
        .with_owner_term_ref_pair(
            ExecutionWord::small(1).unwrap(),
            external_word(1),
            |integer, float| {
                assert!(!integer.exact_equal(&float).unwrap());
                assert!(integer.equivalent_equal(&float).unwrap());
            },
        )
        .unwrap();
    numeric_owner.close();

    let store = persistent_store(&domain);
    let hamt_owner = build_owner(&domain.lease, hamt_only_input(&store, 2, 2)).unwrap();
    hamt_owner
        .with_owner_term_ref_pair(external_word(1), external_word(2), |left, right| {
            assert!(left.exact_equal(&right).unwrap());
            assert!(left.equivalent_equal(&right).unwrap());
            assert_eq!(left.exact_hash().unwrap(), right.exact_hash().unwrap());
        })
        .unwrap();
    hamt_owner.close();
}

#[test]
fn select_val_scalar_exact_comparison_is_allocation_free_and_otp_exact() {
    let domain = Domain::new();
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(big_int(ResidentBigIntSign::Positive, &[u64::MAX, 1])),
                Some(big_int(ResidentBigIntSign::Positive, &[u64::MAX, 1])),
                Some(big_int(ResidentBigIntSign::Negative, &[u64::MAX, 1])),
                Some(float(0.0)),
                Some(float(-0.0)),
                Some(float(1.5)),
            ]
            .into_boxed_slice(),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 6,
        },
    )
    .unwrap();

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
        .with_owner_term_ref_pair(external_word(4), external_word(4), |source, case| {
            assert_eq!(
                source.select_val_exact_scalar_equal(&case).unwrap(),
                Some(true)
            );
        })
        .unwrap();
    owner
        .with_owner_term_ref_pair(external_word(4), external_word(5), |source, case| {
            assert_eq!(
                source.select_val_exact_scalar_equal(&case).unwrap(),
                Some(false),
                "OTP 29 exact equality distinguishes positive and negative zero"
            );
        })
        .unwrap();
    owner
        .with_owner_term_ref_pair(external_word(6), external_word(6), |source, case| {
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
            hamt_descriptors: Box::new([]),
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
            kind: DescriptorRecordKind::ResidentFloat,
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
    let store = persistent_store(&domain);
    let descriptors = vec![
        Some(big_int(ResidentBigIntSign::Negative, &[0x1234, 0x5678])),
        Some(big_int(ResidentBigIntSign::Negative, &[0x1234, 0x5678])),
        Some(float(42.25)),
        Some(float(42.25)),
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
        Some(pid(&domain, 17, 19)),
        Some(pid(&domain, 17, 19)),
        Some(canonical_flat_map()),
        Some(canonical_flat_map()),
    ];
    let resident_count = descriptors.len();
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: descriptors.into_boxed_slice(),
            hamt_descriptors: vec![
                hamt_descriptor_for_store(&store, resident_count),
                hamt_descriptor_for_store(&store, resident_count + 1),
            ]
            .into_boxed_slice(),
            descriptor_capacity: resident_count + 2,
        },
    )
    .unwrap();

    for (left, right) in (1..=resident_count + 2)
        .step_by(2)
        .map(|left| (left, left + 1))
    {
        owner
            .with_owner_term_ref_pair(
                external_word(u32::try_from(left).unwrap()),
                external_word(u32::try_from(right).unwrap()),
                |left, right| {
                    assert!(left.exact_equal(&right).unwrap());
                    assert!(left.equivalent_equal(&right).unwrap());
                    assert_eq!(left.exact_hash().unwrap(), right.exact_hash().unwrap());
                },
            )
            .unwrap();
    }

    owner
        .with_owner_term_ref_pair(
            external_word(u32::try_from(resident_count + 1).unwrap()),
            external_word(u32::try_from(resident_count + 2).unwrap()),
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
            hamt_descriptors: Box::new([]),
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
            hamt_descriptors: Box::new([]),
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
            hamt_descriptors: Box::new([]),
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
                cycle.exact_equal(&cycle),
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
            hamt_descriptors: Box::new([]),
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

fn relocation_fixture(domain: &Domain) -> (RegionSetOwner, Box<[ExecutionWord]>) {
    let input = FreshB5Input {
        young: direct_input_with_capacity(4, 6, DirectStartShape::Boxed),
        old: direct_input_with_capacity(2, 4, DirectStartShape::Cons),
        resident_descriptors: vec![Some(flat_map(2)), Some(native_record(2))].into_boxed_slice(),
        hamt_descriptors: Box::new([]),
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
    unreachable_store: Arc<PersistentMapStore>,
}

fn collection_fixture(domain: &Domain) -> CollectionFixture {
    let unreachable_store = persistent_store(domain);
    let input = FreshB5Input {
        young: direct_input_with_capacity(6, 8, DirectStartShape::Cons),
        old: FreshDirectInput::empty(),
        resident_descriptors: vec![
            Some(big_int(ResidentBigIntSign::Positive, &[u64::MAX])),
            Some(flat_map(2)),
            Some(native_record(2)),
        ]
        .into_boxed_slice(),
        hamt_descriptors: vec![hamt_descriptor_for_store(&unreachable_store, 2)].into_boxed_slice(),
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
        unreachable_store,
    }
}

fn all_admitted_relocation_fixture(domain: &Domain) -> (RegionSetOwner, Box<[ExecutionWord]>) {
    let mut owner = RegionSetOwner::build(&domain.lease, all_admitted_input(domain)).unwrap();
    let young = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let old = owner
        .direct_execution_word_for_test(DirectSpace::Old, 0, DirectKind::Cons)
        .unwrap();
    let big_int = external_word(1);
    let float = external_word(2);
    let reference = external_word(3);
    let magic_reference = external_word(4);
    let fun = external_word(5);
    let port = external_word(6);
    let resource = external_word(7);
    let pid = external_word(8);
    let flat_map = external_word(9);
    let binary = owner
        .direct_execution_word_for_test(DirectSpace::Young, 4, DirectKind::Boxed)
        .unwrap();
    let match_context = external_word(13);
    let native_record = external_word(14);

    owner
        .overwrite_direct_execution_for_test(DirectSpace::Young, 1, old)
        .unwrap();
    owner
        .overwrite_direct_execution_for_test(DirectSpace::Young, 2, flat_map)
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
        .overwrite_descriptor_child_for_test(NonZeroU32::new(5).unwrap(), 0, young)
        .unwrap();
    owner
        .overwrite_descriptor_child_for_test(NonZeroU32::new(5).unwrap(), 1, old)
        .unwrap();
    owner
        .overwrite_descriptor_child_for_test(NonZeroU32::new(9).unwrap(), 0, old)
        .unwrap();
    owner
        .overwrite_descriptor_child_for_test(NonZeroU32::new(9).unwrap(), 1, big_int)
        .unwrap();
    owner
        .overwrite_descriptor_child_for_test(NonZeroU32::new(9).unwrap(), 2, native_record)
        .unwrap();
    owner
        .overwrite_descriptor_child_for_test(NonZeroU32::new(9).unwrap(), 3, flat_map)
        .unwrap();
    owner
        .overwrite_descriptor_child_for_test(NonZeroU32::new(13).unwrap(), 0, binary)
        .unwrap();
    owner
        .overwrite_descriptor_child_for_test(NonZeroU32::new(14).unwrap(), 0, young)
        .unwrap();
    owner
        .overwrite_descriptor_child_for_test(NonZeroU32::new(14).unwrap(), 1, flat_map)
        .unwrap();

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
        flat_map,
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
            Some(flat_map(2)),
        ]
        .into_boxed_slice(),
        hamt_descriptors: Box::new([]),
        descriptor_capacity: 6,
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
            hamt_descriptors: Box::new([]),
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
    BigInt {
        reference: DescriptorReference,
        sign: ResidentBigIntSign,
        limbs: Box<[u64]>,
    },
    Float {
        reference: DescriptorReference,
        bits: u64,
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
        kind: FunKind,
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
    FlatMap {
        reference: DescriptorReference,
        pair_count: usize,
        order: FlatMapPhysicalOrder,
        children: Box<[ExecutionWord]>,
    },
    HamtMap {
        reference: DescriptorReference,
        store_address: usize,
        observation: HamtDescriptorObservation,
    },
    MapOrigin {
        reference: DescriptorReference,
        children: Box<[ExecutionWord]>,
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
        module: AtomIndex,
        name: AtomIndex,
        field_names: Box<[AtomIndex]>,
        children: Box<[ExecutionWord]>,
        is_exported: bool,
    },
}

#[derive(Debug, PartialEq, Eq)]
struct OwnerProjectionState {
    base_address: usize,
    requested_bytes: usize,
    identity: (RegionOwnerGeneration, TermScopeEpoch),
    descriptor: CanonicalDescriptor,
    direct_words: Box<[(DirectSpace, usize, DirectStartShape, ObjectStorageWord)]>,
    descriptors: Box<[DescriptorProjectionState]>,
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
        let one_based_slot = NonZeroU32::new((index + 1) as u32).unwrap();
        let reference = owner.descriptor_reference(one_based_slot).unwrap();
        if reference.kind == DescriptorRecordKind::HamtMap {
            let descriptor = owner.project_hamt_descriptor(reference).unwrap();
            descriptors.push(DescriptorProjectionState::HamtMap {
                reference,
                store_address: Arc::as_ptr(&descriptor.store).addr(),
                observation: descriptor.observe().unwrap(),
            });
            continue;
        }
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
                kind: descriptor.kind,
            });
            continue;
        }
        if reference.kind == DescriptorRecordKind::ResidentMapOrigin {
            let (_, _, record) = source.record_pointer(index).unwrap();
            // SAFETY: the checked record reference names this exact live
            // private descriptor kind in the stopped test owner.
            let descriptor = unsafe { &*record.cast::<ResidentMapOriginDescriptor>().as_ptr() };
            descriptors.push(DescriptorProjectionState::MapOrigin {
                reference,
                children: Box::new(descriptor.children),
            });
            continue;
        }
        descriptors.push(match owner.project_descriptor(reference).unwrap() {
            ResidentDescriptorView::BigInt(descriptor) => DescriptorProjectionState::BigInt {
                reference,
                sign: descriptor.sign,
                limbs: descriptor.limbs.clone(),
            },
            ResidentDescriptorView::Float(descriptor) => DescriptorProjectionState::Float {
                reference,
                bits: descriptor.bits,
            },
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
            ResidentDescriptorView::FlatMap(descriptor) => DescriptorProjectionState::FlatMap {
                reference,
                pair_count: descriptor.pair_count,
                order: descriptor.order,
                children: descriptor.children.slots.clone(),
            },
            ResidentDescriptorView::BinaryLease(descriptor) => {
                DescriptorProjectionState::BinaryLease {
                    reference,
                    payload_address: descriptor.owner.accessible_bytes().as_ptr().addr(),
                    root_identity: descriptor.owner.root_identity(),
                    retained_bytes: descriptor.owner.retained_byte_charge(),
                    generation: descriptor.generation,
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
                    module: descriptor.module.clone(),
                    name: descriptor.name.clone(),
                    field_names: descriptor.field_names.clone(),
                    children: descriptor.children.slots.clone(),
                    is_exported: descriptor.is_exported,
                }
            }
        });
    }
    OwnerProjectionState {
        base_address: source.base.as_ptr().addr(),
        requested_bytes: source.allocation.size(),
        identity: owner.owner_identity().unwrap(),
        descriptor: source.descriptor,
        direct_words: direct_words.into_boxed_slice(),
        descriptors: descriptors.into_boxed_slice(),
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
    // Exhausted Flat replacement must back the next geometric spare slot.
    let exhausted_domain = Domain::new();
    let flat = || {
        ResidentFlatMapDescriptor::new(
            1,
            FlatMapPhysicalOrder::CanonicalAtBuild,
            vec![
                ExecutionWord::small(1).unwrap(),
                ExecutionWord::small(10).unwrap(),
            ]
            .into_boxed_slice(),
        )
        .unwrap()
    };
    let mut exhausted = RegionSetOwner::build(
        &exhausted_domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(ResidentDescriptorInput::FlatMap(flat())),
                Some(ResidentDescriptorInput::FlatMap(flat())),
            ]
            .into_boxed_slice(),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 2,
        },
    )
    .unwrap();
    let mut aliases = [external_word(1), external_word(2)];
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
        let allocation = exhausted.live_base_and_layout().unwrap().1;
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
            assert_eq!(exhausted.live_base_and_layout().unwrap().1, allocation);
            assert_eq!(roots[0], aliases[0]);
            assert_eq!(roots[1], aliases[1]);
        }
        aliases = [roots[0], roots[1]];
        current = roots[2];
        for alias in aliases {
            assert_eq!(
                exhausted
                    .map_update_flat_descriptor(alias)
                    .unwrap()
                    .1
                    .children
                    .slots[1],
                ExecutionWord::small(10).unwrap()
            );
        }
        assert_eq!(
            exhausted
                .map_update_flat_descriptor(current)
                .unwrap()
                .1
                .children
                .slots[1],
            value
        );
        assert_eq!(
            (replacement_young_binary_words, replacement_old_binary_words),
            (0, 0)
        );
        assert!(!retirement_incident);
    }
    let domain = Domain::new();
    let descriptor = ResidentFlatMapDescriptor::new(
        2,
        FlatMapPhysicalOrder::CanonicalAtBuild,
        vec![
            ExecutionWord::small(1).unwrap(),
            ExecutionWord::small(10).unwrap(),
            ExecutionWord::small(3).unwrap(),
            ExecutionWord::small(30).unwrap(),
        ]
        .into_boxed_slice(),
    )
    .unwrap();
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![Some(ResidentDescriptorInput::FlatMap(descriptor))]
                .into_boxed_slice(),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 1,
        },
    )
    .unwrap();
    // A stopped resident growth backs the selected spare directory slots.
    // Flat replacements must not discard that existing typed-record tail.
    let grown = owner
        .grow_stopped_inner(
            Some(&domain.lease),
            Box::new([external_word(1)]),
            B5Growth {
                young_capacity: 0,
                old_capacity: 0,
                cold_capacity: 8,
            },
            RelocationFaultSelector::default(),
        )
        .unwrap_or_else(|failure| panic!("flat reserve: {:?}", failure.rejection));
    owner = grown.owner;
    let source = grown.roots[0];
    let original_identity = owner.owner_identity().unwrap();
    let original_allocation = owner.live_base_and_layout().unwrap().1;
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
    } = replace
    else {
        panic!("a changed Flat value must publish one replacement descriptor")
    };
    assert_eq!(result_root_ordinal, 1);
    assert_eq!(owner.owner_identity().unwrap(), original_identity);
    assert_eq!(owner.live_base_and_layout().unwrap().1, original_allocation);
    assert_eq!(replaced_roots[0], source);
    assert_eq!(
        (replacement_young_binary_words, replacement_old_binary_words),
        (41, 43)
    );
    assert!(!retirement_incident);
    let (_, original_map) = owner.map_update_flat_descriptor(source).unwrap();
    assert_eq!(original_map.children.slots[1], stored_value);
    let (_, replaced) = owner
        .map_update_flat_descriptor(replaced_roots[1])
        .expect("the point result remains Flat");
    assert_eq!(replaced.pair_count, 2);
    assert_eq!(
        replaced.children.slots.as_ref(),
        [
            ExecutionWord::small(1).unwrap(),
            changed_value,
            ExecutionWord::small(3).unwrap(),
            ExecutionWord::small(30).unwrap(),
        ]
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
    assert_eq!(owner.live_base_and_layout().unwrap().1, original_allocation);
    assert_eq!(inserted_roots[0], source);
    let (_, inserted) = owner
        .map_update_flat_descriptor(inserted_roots[1])
        .expect("an insertion below the threshold remains Flat");
    assert_eq!(inserted.pair_count, 3);
    assert_eq!(
        inserted.children.slots.as_ref(),
        [
            ExecutionWord::small(1).unwrap(),
            changed_value,
            inserted_key,
            inserted_value,
            ExecutionWord::small(3).unwrap(),
            ExecutionWord::small(30).unwrap(),
        ]
    );
    let live = LiveB5Source::open(&owner).unwrap();
    assert_eq!(live.descriptor.cold_capacity, 8);
    assert!(
        live.unused_record_reserve().unwrap()
            >= B5LayoutPlan::resident_record_reserve(live.descriptor, 0).unwrap()
    );
    drop(live);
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
        .try_install_prepared_rootless_pid_build(
            &domain.lease,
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
    let (_, retained_map) = owner.map_update_flat_descriptor(inserted_roots[1]).unwrap();
    assert_eq!(retained_map.pair_count, 3);
    assert_eq!(retained_map.children.slots[1], changed_value);
    assert_eq!(retained_map.children.slots[3], inserted_value);
    owner.close();
}

#[test]
fn stopped_term_build_precharge_accounts_for_map_records_without_mutation() {
    let domain = Domain::new();
    let owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let before = owner_projection_state(&owner);
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let value = builder.small(17)?;
        let map = builder.ordered_atom_map(&[(Atom::known("connection_id"), value)])?;
        let node = builder.atom(Atom::known("precharge@localhost"))?;
        let entry = builder.tuple(&[node, map])?;
        let nil = builder.nil()?;
        let result = builder.cons(entry, nil)?;
        builder.select_result(result)
    })
    .unwrap();
    let scalar = PreparedTermBuildPlan::build(0, |builder, _| {
        let value = builder.unsigned_integer(17)?;
        builder.select_result(value)
    })
    .unwrap();
    let mut scalar_charge = 0;
    assert!(
        owner
            .charge_bounded_term_tail_attempt(&domain.lease, 0, &scalar, |work| {
                scalar_charge += work;
            })
            .unwrap()
    );
    assert_eq!(
        scalar_charge, 0,
        "fixed scalar publication is not graph work"
    );
    assert_eq!(
        scalar
            .prepare_rootless_scalar(|_: Atom| -> Result<AtomIndex, ()> {
                panic!("a Small result does not resolve an atom")
            })
            .unwrap(),
        Some(ExecutionWord::small(17).unwrap()),
    );
    assert_eq!(owner_projection_state(&owner), before);
    let mut charged = 0_usize;
    owner
        .charge_term_build_attempt(&domain.lease, 3, &plan, |work| {
            charged = charged.saturating_add(work);
        })
        .unwrap();
    let source_bytes = owner.requested_bytes().unwrap();
    let record_bytes = size_of::<ColdDescriptorSlot>() + size_of::<ResidentFlatMapDescriptor>();
    assert!(charged >= source_bytes.saturating_add(record_bytes));
    assert_eq!(owner_projection_state(&owner), before);
    let mut ineligible_charge = 0usize;
    assert!(
        !owner
            .charge_bounded_term_tail_attempt(&domain.lease, 3, &plan, |work| {
                ineligible_charge = ineligible_charge.saturating_add(work);
            })
            .unwrap()
    );
    assert_eq!(ineligible_charge, 0);
    let tail_plan = PreparedTermBuildPlan::build(3, |builder, roots| {
        let key = builder.existing(roots.get(0).unwrap())?;
        let value = builder.existing(roots.get(1).unwrap())?;
        let accumulator = builder.existing(roots.get(2).unwrap())?;
        let association = builder.tuple(&[key, value])?;
        let result = builder.cons(association, accumulator)?;
        builder.select_result(result)
    })
    .unwrap();
    let mut local_charge = 0usize;
    assert!(
        owner
            .charge_bounded_term_tail_attempt(&domain.lease, 3, &tail_plan, |work| {
                local_charge = local_charge.saturating_add(work);
            })
            .unwrap()
    );
    let mut full_charge = 0usize;
    owner
        .charge_term_build_attempt(&domain.lease, 3, &tail_plan, |work| {
            full_charge = full_charge.saturating_add(work);
        })
        .unwrap();
    assert!(local_charge > 0);
    assert!(full_charge >= source_bytes);
    assert_eq!(owner_projection_state(&owner), before);
    // Ordinary cons growth retains arbitrary source cohorts. Declaring
    // more source roles must not suppress its geometric destination charge.
    let cons_plan = |role_count| {
        PreparedTermBuildPlan::build(role_count, |builder, _| {
            let value = builder.small(17)?;
            let nil = builder.nil()?;
            let result = builder.cons(value, nil)?;
            builder.select_result(result)
        })
        .unwrap()
    };
    let small_cohort = cons_plan(1);
    let large_cohort = cons_plan(66);
    assert!(!large_cohort.is_bounded_cons_build());
    let mut small_charge = 0usize;
    let mut large_charge = 0usize;
    owner
        .charge_term_build_attempt(&domain.lease, 66, &small_cohort, |work| {
            small_charge = small_charge.saturating_add(work);
        })
        .unwrap();
    owner
        .charge_term_build_attempt(&domain.lease, 66, &large_cohort, |work| {
            large_charge = large_charge.saturating_add(work);
        })
        .unwrap();
    assert_eq!(large_charge, small_charge);
    assert_eq!(owner_projection_state(&owner), before);
    // Immutable binary publication charges its actual local record or
    // byte-copy extents, independently of unrelated retained payloads.
    for byte_count in [32, 128] {
        let binary = PreparedTermBuildPlan::build(0, |builder, _| {
            let result = builder.binary(OwnedBinaryBytes::from_vec(vec![0x73; byte_count]))?;
            builder.select_result(result)
        })
        .unwrap();
        let mut binary_charge = 0usize;
        assert!(
            owner
                .charge_bounded_term_tail_attempt(&domain.lease, 0, &binary, |work| {
                    binary_charge = binary_charge.saturating_add(work);
                })
                .unwrap()
        );
        assert!(binary_charge > byte_count);
        assert_eq!(owner_projection_state(&owner), before);
    }
    let placeholder = OwnedBitstringBytes::try_from_vec(vec![0x73; 128], 1024).unwrap();
    let writable = PreparedTermBuildPlan::build(0, |builder, _| {
        let result = builder
            .active_writable_from_placeholder(&placeholder, RegionSetWritableAppendMode::Private)?;
        builder.select_result(result)
    })
    .unwrap();
    let mut writable_charge = 0usize;
    assert!(
        !owner
            .charge_bounded_term_tail_attempt(&domain.lease, 0, &writable, |work| {
                writable_charge = writable_charge.saturating_add(work);
            })
            .unwrap()
    );
    assert_eq!(writable_charge, 0);

    let mut alias_owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let seed = PreparedTermBuildPlan::build(0, |builder, _| {
        let result = builder.binary(OwnedBinaryBytes::from_vec(vec![0x61; 128]))?;
        builder.select_result(result)
    })
    .unwrap()
    .prepare_same_vm_process_term_build_with_transient_pins(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        0,
        0,
    )
    .unwrap();
    let seed = alias_owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            seed,
        )
        .unwrap();
    let source = alias_owner
        .with_owner_term_ref(seed.exported_root, |value| {
            value.prepare_binary_match_source().unwrap().unwrap()
        })
        .unwrap();
    let alias = PreparedTermBuildCohortPlan::build(1, |builder, roots| {
        let context = builder.binary_match_context_from_root(roots.get(0).unwrap(), &source)?;
        let tail = builder.binary_match_tail_from_root(roots.get(0).unwrap(), &source)?;
        builder.select_cohort_results(&[context, tail, context])
    })
    .unwrap()
    .into_transaction_plan();
    let alias_before = owner_projection_state(&alias_owner);
    let mut alias_charge = 0usize;
    assert!(
        alias_owner
            .charge_bounded_term_tail_attempt(&domain.lease, 1, &alias, |work| {
                alias_charge = alias_charge.saturating_add(work);
            })
            .unwrap()
    );
    assert!(alias_charge > 0);
    assert_eq!(owner_projection_state(&alias_owner), alias_before);
    drop(alias);
    drop(source);
    alias_owner.close();

    // Duplicate immediate outputs have no extra graph nodes, but their
    // ordered result scratch and publication are real linear work.
    let scalar_outputs = |count| {
        PreparedTermBuildCohortPlan::build(0, |builder, _| {
            let value = builder.small(17)?;
            let outputs = vec![value; count];
            builder.select_cohort_results(&outputs)
        })
        .unwrap()
        .into_transaction_plan()
    };
    let one = scalar_outputs(1);
    let many = scalar_outputs(513);
    let mut one_local = 0usize;
    let mut many_local = 0usize;
    assert!(
        owner
            .charge_bounded_term_tail_attempt(&domain.lease, 0, &one, |work| {
                one_local = one_local.saturating_add(work);
            })
            .unwrap()
    );
    assert!(
        owner
            .charge_bounded_term_tail_attempt(&domain.lease, 0, &many, |work| {
                many_local = many_local.saturating_add(work);
            })
            .unwrap()
    );
    assert!(many_local > one_local);
    let mut one_full = 0usize;
    let mut many_full = 0usize;
    owner
        .charge_term_build_attempt(&domain.lease, 0, &one, |work| {
            one_full = one_full.saturating_add(work);
        })
        .unwrap();
    owner
        .charge_term_build_attempt(&domain.lease, 0, &many, |work| {
            many_full = many_full.saturating_add(work);
        })
        .unwrap();
    assert!(many_full > one_full);
    assert_eq!(owner_projection_state(&owner), before);
    let foreign = Domain::new();
    let mut foreign_charge = 0;
    assert!(
        owner
            .charge_term_build_attempt(&foreign.lease, 3, &plan, |work| {
                foreign_charge += work;
            })
            .is_err()
    );
    assert_eq!(foreign_charge, 0);
    assert!(
        owner
            .charge_bounded_term_tail_attempt(&foreign.lease, 3, &tail_plan, |work| {
                foreign_charge = foreign_charge.saturating_add(work);
            })
            .is_err()
    );
    assert_eq!(foreign_charge, 0);
    assert_eq!(owner_projection_state(&owner), before);
    owner.close();
}
#[test]
fn single_cons_loan_preserves_aliases_callback_refusal_and_capacity_miss() {
    let domain = Domain::new();
    let mut young = FreshDirectInput::empty();
    young.capacity = 4;
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young,
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 0,
        },
    )
    .unwrap();
    let base = RegionSetFragmentInstallVHeapBase {
        young_binary_words: 0,
        old_binary_words: 0,
    };
    let untouched = owner_projection_state(&owner);
    let original = atom("cons_original");
    for resolved in [
        atom("cons_other"),
        AtomIndex::pack(original.atom().clone(), 0, 1),
    ] {
        let refusal = owner.try_rooted_cons_build(&domain.lease, base, |loan| {
            loan.validate_publication().unwrap();
            let word = loan.resolve_atom(original.atom().clone(), &mut |_| {
                Ok::<_, ()>(resolved.clone())
            })?;
            Ok::<_, TermBuildPlanPreparationRejection<()>>([word, loan.nil()])
        });
        assert!(matches!(
            refusal,
            Ok(Err(TermBuildPlanPreparationRejection::AtomIdentity))
        ));
        assert_eq!(owner_projection_state(&owner), untouched);
    }
    let first = owner
        .try_rooted_cons_build(&domain.lease, base, |loan| {
            loan.validate_publication().unwrap();
            Ok::<_, ()>([loan.small(7).unwrap(), loan.nil()])
        })
        .unwrap()
        .unwrap()
        .unwrap();
    let alias = first.exported_root;
    let before = owner_projection_state(&owner);
    let refusal = owner.try_rooted_cons_build(&domain.lease, base, |loan| {
        loan.qualify_register(alias).unwrap();
        Err::<[ExecutionWord; 2], _>(())
    });
    assert!(matches!(refusal, Ok(Err(()))));
    assert_eq!(owner_projection_state(&owner), before);
    let second = owner
        .try_rooted_cons_build(&domain.lease, base, |loan| {
            let tail = loan.qualify_register(alias).unwrap();
            loan.validate_publication().unwrap();
            Ok::<_, ()>([loan.small(8).unwrap(), tail])
        })
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(second.rewritten_existing_roots.is_none());
    assert_eq!(
        owner_projection_state(&owner).base_address,
        before.base_address
    );
    assert!(owner.with_owner_term_ref(alias, |_| ()).is_ok());
    let full = owner_projection_state(&owner);
    let miss = owner.try_rooted_cons_build(&domain.lease, base, |loan| {
        let tail = loan.qualify_register(second.exported_root).unwrap();
        loan.validate_publication().unwrap();
        Ok::<_, ()>([loan.small(9).unwrap(), tail])
    });
    assert!(matches!(miss, Ok(Ok(None))));
    assert_eq!(owner_projection_state(&owner), full);
    owner.close();
}

#[test]
fn rooted_tuple_loan_preserves_aliases_and_capacity_miss() {
    let domain = Domain::new();
    let mut young = FreshDirectInput::empty();
    young.capacity = 4;
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young,
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 0,
        },
    )
    .unwrap();
    let base = RegionSetFragmentInstallVHeapBase {
        young_binary_words: 0,
        old_binary_words: 0,
    };
    let before = owner_projection_state(&owner);
    let first = owner
        .try_rooted_tuple_build(&domain.lease, base, |loan| {
            loan.begin(1).unwrap();
            let value = loan.inputs().small(7).unwrap();
            loan.push(value).unwrap();
            loan.inputs().validate_publication().unwrap();
            Ok::<_, ()>(())
        })
        .unwrap()
        .unwrap()
        .unwrap();
    let second = owner
        .try_rooted_tuple_build(&domain.lease, base, |loan| {
            let value = loan.inputs().qualify_register(first.exported_root).unwrap();
            loan.begin(1).unwrap();
            loan.push(value).unwrap();
            loan.inputs().validate_publication().unwrap();
            Ok::<_, ()>(())
        })
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(second.rewritten_existing_roots.is_none());
    assert_eq!(
        owner_projection_state(&owner).base_address,
        before.base_address
    );
    assert!(
        owner
            .with_owner_term_ref(first.exported_root, |_| ())
            .is_ok()
    );
    let full = owner_projection_state(&owner);
    let miss = owner.try_rooted_tuple_build(&domain.lease, base, |loan| {
        let value = loan
            .inputs()
            .qualify_register(second.exported_root)
            .unwrap();
        loan.begin(1).unwrap();
        loan.push(value).unwrap();
        loan.inputs().validate_publication().unwrap();
        Ok::<_, ()>(())
    });
    assert!(matches!(miss, Ok(Ok(None))));
    assert_eq!(owner_projection_state(&owner), full);
    owner.close();
}

#[test]
fn lexical_peer_graph_copy_preserves_aliases_and_miss_owners() {
    let domain = Domain::new();
    let build = || {
        let mut young = FreshDirectInput::empty();
        young.capacity = 4;
        RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young,
                old: FreshDirectInput::empty(),
                resident_descriptors: Box::new([]),
                hamt_descriptors: Box::new([]),
                descriptor_capacity: 0,
            },
        )
        .unwrap()
    };
    let mut sender = build();
    let mut receiver = build();
    let base = RegionSetFragmentInstallVHeapBase {
        young_binary_words: 0,
        old_binary_words: 0,
    };
    let root = sender
        .try_rooted_tuple_build(&domain.lease, base, |loan| {
            loan.begin(1)?;
            let value = loan.inputs().small(7).expect("the fixture scalar fits");
            loan.push(value)?;
            Ok::<_, RegionSetTermBuildRejection>(())
        })
        .unwrap()
        .unwrap()
        .unwrap()
        .exported_root;
    let source_before = owner_projection_state(&sender);
    let target_before = owner_projection_state(&receiver);
    let dropped =
        receiver.with_prepared_resident_graph_copy(&sender, &domain.lease, &[root], base, |loan| {
            assert!(loan.is_some());
            drop(loan);
        });
    assert!(dropped.is_ok());
    assert_eq!(owner_projection_state(&receiver), target_before);
    assert_eq!(owner_projection_state(&sender), source_before);
    let mut copied = receiver
        .try_copy_resident_graph_from(&sender, &domain.lease, &[root, root], base)
        .unwrap()
        .expect("the original two-word graph fits");
    let outputs = copied.take_cohort_outputs().unwrap();
    assert_eq!(outputs[0], outputs[1]);
    assert_ne!(outputs[0], root);
    assert_eq!(owner_projection_state(&sender), source_before);
    assert_eq!(
        owner_projection_state(&receiver).base_address,
        target_before.base_address
    );
    receiver
        .try_copy_resident_graph_from(&sender, &domain.lease, &[root], base)
        .unwrap()
        .unwrap();
    let full = owner_projection_state(&receiver);
    assert!(
        receiver
            .try_copy_resident_graph_from(&sender, &domain.lease, &[root], base)
            .unwrap()
            .is_none()
    );
    assert_eq!(owner_projection_state(&receiver), full);
    assert_eq!(owner_projection_state(&sender), source_before);
    let foreign = Domain::new();
    assert!(
        receiver
            .try_copy_resident_graph_from(&sender, &foreign.lease, &[root], base)
            .is_err()
    );
    assert_eq!(owner_projection_state(&receiver), full);
    sender.close();
    receiver.close();
}

#[test]
fn bounded_cons_builder_grows_once_then_preserves_unselected_root_coordinates() {
    let scalar = PreparedTermBuildPlan::build(0, |builder, _| {
        let result = builder.small(17)?;
        builder.select_result(result)
    })
    .unwrap();
    assert!(!scalar.is_bounded_cons_build());
    let scalar = scalar
        .prepare_same_vm_process_term_build(
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
        )
        .unwrap();
    assert!(scalar.nodes.is_empty());
    assert_eq!(scalar.direct_words, 0);
    assert_eq!(scalar.cold_descriptors, 0);
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let young = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let old = owner
        .direct_execution_word_for_test(DirectSpace::Old, 0, DirectKind::Cons)
        .unwrap();
    let make_plan = || {
        PreparedTermBuildPlan::build(2, |builder, roots| {
            let head = builder.existing(roots.get(0).unwrap())?;
            let mut tail = builder.existing(roots.get(1).unwrap())?;
            for _ in 0..8 {
                tail = builder.cons(head, tail)?;
            }
            builder.select_result(tail)
        })
        .unwrap()
    };
    let plan = make_plan();
    assert!(plan.is_bounded_cons_build());
    let appended_plan = make_plan()
        .prepare_same_vm_process_term_build_with_transient_pins(
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            0,
            2,
        )
        .unwrap();
    let plan = plan
        .prepare_same_vm_process_term_build_with_transient_pins(
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            0,
            2,
        )
        .unwrap();
    let base = RegionSetFragmentInstallVHeapBase {
        young_binary_words: 71,
        old_binary_words: 83,
    };
    assert!(
        owner
            .try_install_prepared_cons_build(&domain.lease, &[young, old], &plan, base)
            .unwrap()
            .is_none()
    );
    // The slow caller supplies its complete collector prefix. This case
    // uses the same roots as the selected cohort, as ordinary source pins
    // would be appended and rebound by the GC facade.
    let grown = owner
        .install_prepared_term_build(&domain.lease, Box::new([young, old]), base, plan)
        .unwrap();
    let rewritten = grown.rewritten_existing_roots.unwrap();
    let identity = owner.root_scan_identity(&domain.lease).unwrap();
    assert!(owner.shallow_validate_root_word(&identity, young).is_err());
    let preserved_old = rewritten[1];
    let first = grown.exported_root;
    // The local-tail entry reaches the cons writer without admitting the
    // unselected old root into a complete moving inventory.
    let appended = match owner.try_install_prepared_term_tail_build(
        &domain.lease,
        &[rewritten[0], first],
        appended_plan,
        base,
    ) {
        Ok(Ok(commit)) => commit,
        Ok(Err(_)) => panic!("the fitting bounded cons plan must use the local tail writer"),
        Err((_, rejection)) => panic!("bounded cons tail refused: {rejection:?}"),
    };
    assert!(appended.rewritten_existing_roots.is_none());
    let after = owner.root_scan_identity(&domain.lease).unwrap();
    assert!(identity.same_publication(&after));
    owner
        .shallow_validate_root_word(&after, preserved_old)
        .unwrap();
    owner.shallow_validate_root_word(&after, first).unwrap();
    assert_eq!(appended.constructed_objects, 8);
    assert_eq!(appended.replacement_young_binary_words, 71);
    owner
        .with_owner_term_ref(appended.exported_root, |list| {
            assert_eq!(
                list.visit_list(32, |_| true).unwrap(),
                RegionSetListVisit::Proper { elements: 17 }
            );
        })
        .unwrap();
    // A one-tuple ordinary result uses spare capacity without moving an
    // unselected nested list or changing binary heap accounting.
    let tuple_plan = || {
        PreparedTermBuildPlan::build(1, |builder, roots| {
            let nested = builder.existing(roots.get(0).unwrap())?;
            let scalar = builder.small(29)?;
            let result = builder.tuple(&[nested, scalar])?;
            builder.select_result(result)
        })
        .unwrap()
        .prepare_same_vm_process_term_build_with_transient_pins(
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            0,
            1,
        )
        .unwrap()
    };
    let before_tuple = owner.root_scan_identity(&domain.lease).unwrap();
    let before_state = owner_projection_state(&owner);
    let mut malformed = tuple_plan();
    let field = match &malformed.nodes[0] {
        TermBuildNode::Tuple { fields } => fields[0],
        _ => unreachable!(),
    };
    malformed.values[field] = PreparedTermBuildValue::ExistingRoot(9);
    assert!(
        owner
            .install_prepared_term_build(
                &domain.lease,
                Box::new([first, preserved_old]),
                base,
                malformed,
            )
            .is_err()
    );
    assert_eq!(owner_projection_state(&owner), before_state);
    let tuple = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([first, preserved_old]),
            base,
            tuple_plan(),
        )
        .unwrap();
    assert!(tuple.rewritten_existing_roots.is_none());
    assert!(before_tuple.same_publication(&owner.root_scan_identity(&domain.lease).unwrap()));
    assert_eq!(tuple.replacement_young_binary_words, 71);
    assert_eq!(tuple.replacement_old_binary_words, 83);
    owner
        .shallow_validate_root_word(&before_tuple, preserved_old)
        .unwrap();
    owner
        .with_owner_term_ref(tuple.exported_root, |value| {
            assert_eq!(value.tuple_arity().unwrap(), Some(2));
            value
                .with_tuple_element(0, |nested| {
                    assert_eq!(
                        nested.visit_list(32, |_| true).unwrap(),
                        RegionSetListVisit::Proper { elements: 9 }
                    );
                })
                .unwrap()
                .unwrap();
        })
        .unwrap();
    // Longer sealed cons results use the same generic tail writer. A
    // capacity miss preserves the plan and every source before growth.
    let count = (LiveB5Source::open(&owner)
        .unwrap()
        .descriptor
        .young_capacity
        / 2
        + 1)
    .max(65);
    let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
        let mut tail = builder.existing(roots.get(0).unwrap())?;
        for index in (0..count).rev() {
            let head = builder.small(i64::try_from(index).unwrap())?;
            tail = builder.cons(head, tail)?;
        }
        builder.select_result(tail)
    })
    .unwrap();
    assert!(!plan.is_bounded_cons_build());
    let plan = plan
        .prepare_same_vm_process_term_build_with_transient_pins(
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            0,
            1,
        )
        .unwrap();
    let before = owner_projection_state(&owner);
    let plan = match owner.try_install_prepared_term_tail_build(&domain.lease, &[first], plan, base)
    {
        Ok(Err(plan)) => plan,
        _ => panic!("the complete long cons plan survives its capacity miss"),
    };
    assert_eq!(owner_projection_state(&owner), before);
    let source = LiveB5Source::open(&owner).unwrap();
    let capacity = source.descriptor.young_len + count * 2;
    let old_capacity = source.descriptor.old_capacity;
    let cold_capacity = source.descriptor.cold_capacity;
    drop(source);
    let grown = owner
        .grow_stopped(
            Box::new([first, preserved_old, tuple.exported_root]),
            B5Growth {
                young_capacity: capacity,
                old_capacity,
                cold_capacity,
            },
        )
        .unwrap_or_else(|_| panic!("reserve genuine capacity for the retained cons plan"));
    let mut owner = grown.owner;
    let first = grown.roots[0];
    let unselected = grown.roots[1];
    let before = owner.root_scan_identity(&domain.lease).unwrap();
    let allocation = owner.live_base_and_layout().unwrap();
    let appended =
        match owner.try_install_prepared_term_tail_build(&domain.lease, &[first], plan, base) {
            Ok(Ok(commit)) => commit,
            _ => panic!("a long sealed cons result fits the original generic tail"),
        };
    assert_eq!(owner.live_base_and_layout().unwrap(), allocation);
    assert!(before.same_publication(&owner.root_scan_identity(&domain.lease).unwrap()));
    assert!(appended.rewritten_existing_roots.is_none());
    owner.shallow_validate_root_word(&before, first).unwrap();
    owner
        .shallow_validate_root_word(&before, unselected)
        .unwrap();
    assert_eq!(appended.constructed_objects, count);
    assert_eq!(appended.replacement_young_binary_words, 71);
    assert_eq!(appended.replacement_old_binary_words, 83);
    owner
        .with_owner_term_ref(appended.exported_root, |list| {
            assert_eq!(
                list.visit_list(count + 9, |_| true).unwrap(),
                RegionSetListVisit::Proper {
                    elements: count + 9
                }
            );
        })
        .unwrap();
    owner.close();
}

#[test]
fn bounded_cons_growth_precharge_covers_vacant_capacity_and_deep_payloads() {
    let domain = Domain::new();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let head = builder.small(1)?;
        let tail = builder.nil()?;
        let result = builder.cons(head, tail)?;
        builder.select_result(result)
    })
    .unwrap()
    .prepare_same_vm_process_term_build_with_transient_pins(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        0,
        0,
    )
    .unwrap();
    let limbs = vec![1; 4096];
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: direct_input_with_capacity(2, 4096, DirectStartShape::Boxed),
            old: direct_input_with_capacity(2, 2048, DirectStartShape::Cons),
            resident_descriptors: vec![
                Some(big_int(ResidentBigIntSign::Positive, &limbs)),
                Some(fun(&domain, vec![nil_word(); 127].into_boxed_slice())),
                Some(flat_map(32)),
                Some(native_record(32)),
            ]
            .into_boxed_slice(),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 4,
        },
    )
    .unwrap();
    let identity = owner.root_scan_identity(&domain.lease).unwrap();
    let descriptor = owner.current_descriptor().unwrap();
    let capacity =
        RegionSetOwner::term_build_growth_capacity(descriptor, plan.direct_words).unwrap();
    let mut charges = Vec::new();
    owner
        .charge_prepared_cons_growth_attempt(&domain.lease, 23, &plan, |work| {
            // Both callbacks run while the exact stopped source still owns all
            // coordinates. Merely asking for the attempt bound publishes nothing.
            assert!(identity.same_publication(&owner.root_scan_identity(&domain.lease).unwrap()));
            charges.push(work);
        })
        .unwrap();
    assert_eq!(charges.len(), 2);
    // Source vacant words, destination vacant initialization, complete
    // roots, and cold directory traversal are covered before metadata reads.
    assert!(charges[0] >= (4096 + 2048 + capacity + 2048 + 23) * 8);
    // Actual copied cold extents contribute independently of descriptor
    // count: BigInt limbs, Fun environment, map children, and record fields.
    assert!(charges[1] >= (4096 + 127 + 64 + 64) * 8);
    assert_eq!(owner.current_descriptor().unwrap(), descriptor);
    owner.close();
}

#[test]
fn direct_term_builder_rewrites_complete_roots_and_links_existing_values_atomically() {
    assert!(matches!(
        TermBuildRootMap::from_complete_inventory_ordinals(2, Box::new([0, 2])),
        Err(TermBuildRootMapRejection::OutOfRange {
            local_ordinal: 1,
            complete_ordinal: 2,
            complete_root_count: 2,
        })
    ));
    assert!(matches!(
        TermBuildRootMap::from_complete_inventory_ordinals(2, Box::new([1, 1])),
        Err(TermBuildRootMapRejection::Duplicate {
            first_local_ordinal: 0,
            second_local_ordinal: 1,
            complete_ordinal: 1,
        })
    ));
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let young = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let old = owner
        .direct_execution_word_for_test(DirectSpace::Old, 0, DirectKind::Cons)
        .unwrap();
    let stale = [young, old];
    let plan = PreparedTermBuildPlan::build(2, |builder, roots| {
        let young = builder.existing(roots.get(0).unwrap())?;
        let old = builder.existing(roots.get(1).unwrap())?;
        let value = builder.small(29)?;
        let nil = builder.nil()?;
        let list = builder.cons(value, nil)?;
        let linked = builder.cons(young, list)?;
        let result = builder.tuple(&[old, linked])?;
        builder.select_result(result)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(2, Box::new([0, 1])).unwrap(),
    )
    .unwrap();
    let commit = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([young, old]),
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 71,
                old_binary_words: 83,
            },
            plan,
        )
        .unwrap();
    assert_eq!(commit.constructed_objects, 3);
    assert_eq!(commit.constructed_words, 7);
    assert_eq!(commit.replacement_young_binary_words, 71);
    assert_eq!(commit.replacement_old_binary_words, 83);
    assert!(!commit.retirement_incident);
    let rewritten = commit.rewritten_existing_roots.unwrap();
    assert_eq!(rewritten.len(), 2);
    let identity = owner.root_scan_identity(&domain.lease).unwrap();
    for word in rewritten.iter().copied() {
        owner.shallow_validate_root_word(&identity, word).unwrap();
    }
    for word in stale {
        assert!(owner.shallow_validate_root_word(&identity, word).is_err());
    }

    owner
        .with_owner_term_ref(commit.exported_root, |result| {
            assert_eq!(result.tuple_arity().unwrap(), Some(2));
            result
                .with_tuple_element(0, |existing_old| {
                    assert_eq!(existing_old.tuple_arity().unwrap(), None);
                    existing_old
                        .with_cons(|head, tail| {
                            assert!(head.is_nil());
                            assert!(tail.is_nil());
                        })
                        .unwrap()
                        .unwrap();
                })
                .unwrap()
                .unwrap();
            result
                .with_tuple_element(1, |linked| {
                    linked
                        .with_cons(|existing_young, list| {
                            assert_eq!(existing_young.tuple_arity().unwrap(), Some(1));
                            list.with_cons(|head, tail| {
                                assert_eq!(head.as_small(), Some(29));
                                assert!(tail.is_nil());
                            })
                            .unwrap()
                            .unwrap();
                        })
                        .unwrap()
                        .unwrap();
                })
                .unwrap()
                .unwrap();
        })
        .unwrap();
    // The first compound capacity miss leaves a vacant tail for the
    // next association append. The unrelated old root is not inventoried.
    let before = owner.root_scan_identity(&domain.lease).unwrap();
    let next = PreparedTermBuildPlan::build(1, |builder, roots| {
        let previous = builder.existing(roots.get(0).unwrap())?;
        let value = builder.small(31)?;
        let association = builder.tuple(&[value, previous])?;
        let nil = builder.nil()?;
        let list = builder.cons(association, nil)?;
        builder.select_result(list)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([0])).unwrap(),
    )
    .unwrap();
    let appended = match owner.try_install_prepared_term_tail_build(
        &domain.lease,
        &[commit.exported_root],
        next,
        RegionSetFragmentInstallVHeapBase {
            young_binary_words: 71,
            old_binary_words: 83,
        },
    ) {
        Ok(Ok(commit)) => commit,
        _ => panic!("compound growth leaves a fitting association tail"),
    };
    assert!(before.same_publication(&owner.root_scan_identity(&domain.lease).unwrap()));
    assert!(appended.rewritten_existing_roots.is_none());
    assert_eq!(appended.constructed_objects, 2);
    assert_eq!(appended.constructed_words, 5);
    assert_eq!(appended.replacement_young_binary_words, 71);
    assert_eq!(appended.replacement_old_binary_words, 83);
    for word in rewritten.iter().copied().chain([commit.exported_root]) {
        owner.shallow_validate_root_word(&before, word).unwrap();
    }
    owner
        .with_owner_term_ref(appended.exported_root, |list| {
            list.with_cons(|head, tail| {
                assert!(tail.is_nil());
                head.with_tuple_element(0, |value| assert_eq!(value.as_small(), Some(31)))
                    .unwrap()
                    .unwrap();
            })
            .unwrap()
            .unwrap();
        })
        .unwrap();

    // Independently selected graphs and duplicate outputs survive the same
    // moving transaction without a temporary aggregation tuple.
    let mut cohort_owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let make_cohort = || {
        PreparedTermBuildCohortPlan::build(1, |builder, roots| {
            let existing = builder.existing(roots.get(0).unwrap())?;
            let first = builder.small(37)?;
            let second = builder.small(41)?;
            let nil = builder.nil()?;
            let left = builder.cons(first, nil)?;
            let right = builder.cons(second, nil)?;
            builder.select_cohort_results(&[left, right, existing, left])?;
            assert!(matches!(
                builder.select_result(existing),
                Err(RegionSetTermBuildRejection::ResultSelection)
            ));
            Ok(())
        })
        .unwrap()
        .into_transaction_plan()
        .prepare_same_vm_process_term_build_with_transient_pins(
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            0,
            1,
        )
        .unwrap()
    };
    let cohort = cohort_owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([ExecutionWord::small(43).unwrap()]),
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 0,
                old_binary_words: 0,
            },
            make_cohort(),
        )
        .unwrap();
    let outputs = cohort.cohort_outputs.unwrap();
    assert_eq!(outputs.len(), 4);
    assert_eq!(outputs[0], outputs[3]);
    assert_eq!(outputs[2], ExecutionWord::small(43).unwrap());
    for (word, expected) in outputs[..2].iter().copied().zip([37, 41]) {
        cohort_owner
            .with_owner_term_ref(word, |value| {
                value
                    .with_cons(|head, tail| {
                        assert_eq!(head.as_small(), Some(expected));
                        assert!(tail.is_nil());
                    })
                    .unwrap()
                    .unwrap();
            })
            .unwrap();
    }
    cohort_owner.close();

    // A refusal after resolving every output retains the exact ordered
    // plan and source pins. Retrying publishes the whole cohort once.
    let mut fitting_owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: direct_input_with_capacity(0, 64, DirectStartShape::Cons),
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 4,
        },
    )
    .unwrap();
    let seed = PreparedTermBuildPlan::build(0, |builder, _| {
        let binary = builder.binary(OwnedBinaryBytes::from_vec(vec![0x61; 128]))?;
        builder.select_result(binary)
    })
    .unwrap()
    .prepare_same_vm_process_term_build_with_transient_pins(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        0,
        0,
    )
    .unwrap();
    let seed = fitting_owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            seed,
        )
        .unwrap();
    let binary_plan = PreparedTermBuildCohortPlan::build(1, |builder, roots| {
        let binary = builder.binary(OwnedBinaryBytes::from_vec(vec![0x73; 128]))?;
        let existing = builder.existing(roots.get(0).unwrap())?;
        builder.select_cohort_results(&[binary, existing, binary])
    })
    .unwrap()
    .into_transaction_plan()
    .prepare_same_vm_process_term_build_with_transient_pins(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        0,
        1,
    )
    .unwrap();
    let pin = seed.exported_root;
    let before = fitting_owner.root_scan_identity(&domain.lease).unwrap();
    let retained = match fitting_owner.try_install_prepared_term_tail_build(
        &domain.lease,
        &[pin],
        binary_plan,
        RegionSetFragmentInstallVHeapBase {
            young_binary_words: usize::MAX,
            old_binary_words: 0,
        },
    ) {
        Err((plan, _rejection)) => plan,
        _ => panic!("binary accounting overflow must preserve the cohort plan"),
    };
    assert!(before.same_publication(&fitting_owner.root_scan_identity(&domain.lease).unwrap()));
    assert_eq!(retained.cohort_outputs.as_ref().unwrap().values.len(), 3);
    let retried = match fitting_owner.try_install_prepared_term_tail_build(
        &domain.lease,
        &[pin],
        retained,
        RegionSetFragmentInstallVHeapBase {
            young_binary_words: seed.replacement_young_binary_words,
            old_binary_words: 0,
        },
    ) {
        Ok(Ok(commit)) => commit,
        _ => panic!("the same admitted binary cohort fits after accounting refusal"),
    };
    let outputs = retried.cohort_outputs.unwrap();
    assert_eq!(outputs.len(), 3);
    assert_eq!(outputs[0], outputs[2]);
    assert_eq!(outputs[1], pin);
    fitting_owner
        .with_owner_term_ref(outputs[0], |value| {
            assert_eq!(
                value.copy_aligned_bitstring_bytes().unwrap().unwrap(),
                vec![0x73; 128]
            );
        })
        .unwrap();
    fitting_owner.close();
    owner.close();
}

#[test]
fn direct_term_builder_shallow_tuple_update_stages_values_and_rejects_shape() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: direct_input(4, DirectStartShape::Boxed),
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 0,
        },
    )
    .unwrap();
    let source = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let complete_roots = Box::new([
        source,
        ExecutionWord::small(17).unwrap(),
        ExecutionWord::small(29).unwrap(),
    ]);
    let plan = PreparedTermBuildPlan::build(3, |builder, roots| {
        let source = builder.existing(roots.get(0).unwrap())?;
        let first = builder.existing(roots.get(1).unwrap())?;
        let final_value = builder.existing(roots.get(2).unwrap())?;
        let result = builder.tuple_update(source, 3, &[(1, first), (1, final_value)])?;
        builder.select_result(result)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(3, Box::new([0, 1, 2])).unwrap(),
    )
    .unwrap();
    let commit = owner
        .install_prepared_term_build(
            &domain.lease,
            complete_roots,
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap();
    assert_eq!(commit.constructed_objects, 1);
    assert_eq!(commit.constructed_words, 4);
    owner
        .with_owner_term_ref(commit.exported_root, |tuple| {
            assert_eq!(tuple.tuple_arity().unwrap(), Some(3));
            tuple
                .with_tuple_element(0, |value| assert!(value.is_nil()))
                .unwrap()
                .unwrap();
            tuple
                .with_tuple_element(1, |value| assert_eq!(value.as_small(), Some(29)))
                .unwrap()
                .unwrap();
            tuple
                .with_tuple_element(2, |value| assert!(value.is_nil()))
                .unwrap()
                .unwrap();
        })
        .unwrap();

    let rewritten_source = commit.rewritten_existing_roots.unwrap()[0];
    let before = owner_projection_state(&owner);
    let identity = owner.root_scan_identity(&domain.lease).unwrap();
    let invalid = PreparedTermBuildPlan::build(1, |builder, roots| {
        let source = builder.existing(roots.get(0).unwrap())?;
        let result = builder.tuple_update(source, 4, &[])?;
        builder.select_result(result)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([0])).unwrap(),
    )
    .unwrap();
    let failure = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([rewritten_source]),
            RegionSetFragmentInstallVHeapBase::default(),
            invalid,
        )
        .unwrap_err();
    assert_eq!(
        failure,
        RegionSetTermBuildRejection::TupleUpdateSource {
            expected: 4,
            observed: Some(3),
        }
    );
    assert_eq!(owner_projection_state(&owner), before);
    owner
        .shallow_validate_root_word(&identity, rewritten_source)
        .unwrap();
    owner.close();
}

#[test]
fn direct_term_builder_installs_external_and_wire_local_funs() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let creator = domain.vm.mint_pid(0, 0).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let external = builder.external_fun(
            Atom::from_utf8(b"lists").unwrap(),
            Atom::from_utf8(b"reverse").unwrap(),
            1,
        )?;
        let captured = builder.small(41)?;
        let local = builder.local_fun(
            Atom::from_utf8(b"wire_fun").unwrap(),
            creator.clone(),
            2,
            7,
            5,
            91,
            [0x5a; 16],
            &[captured],
        )?;
        let loaded = builder.loaded_local_fun(
            Atom::from_utf8(b"loaded_fun").unwrap(),
            Atom::from_utf8(b"-run/1-fun-0-").unwrap(),
            creator.clone(),
            1,
            23,
            11,
            -9,
            37,
            Some([0xa5; 16]),
            &[captured],
        )?;
        // A DREAM constructed input can omit the digest. Standard OTP
        // NEW_FUN headers always carry it, and removed FUN_EXT is rejected.
        let missing_digest = builder.loaded_local_fun(
            Atom::from_utf8(b"loaded_fun").unwrap(),
            Atom::from_utf8(b"-run/1-fun-0-").unwrap(),
            creator.clone(),
            1,
            24,
            12,
            -17,
            99,
            None,
            &[captured],
        )?;
        let result = builder.tuple(&[external, local, loaded, missing_digest])?;
        builder.select_result(result)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |atom| -> Result<AtomIndex, core::convert::Infallible> {
            Ok(atom_registry::intern_atom(&atom))
        },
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
    owner
        .with_owner_term_ref(commit.exported_root, |tuple| {
            tuple
                .with_tuple_element(0, |external| {
                    assert_eq!(external.callable_arity().unwrap(), Some(1));
                })
                .unwrap()
                .unwrap();
            tuple
                .with_tuple_element(1, |local| {
                    assert_eq!(local.callable_arity().unwrap(), Some(2));
                })
                .unwrap()
                .unwrap();
            tuple
                .with_tuple_element(2, |loaded| {
                    let metadata = loaded
                        .fun_metadata()
                        .unwrap()
                        .expect("the loaded result is a local fun");
                    assert_eq!(metadata.module().atom().as_str(), "loaded_fun");
                    assert_eq!(metadata.function().atom().as_str(), "-run/1-fun-0-");
                    assert_eq!(metadata.creator(), Some(&creator));
                    assert_eq!(metadata.arity(), 1);
                    assert_eq!(metadata.fun_label(), 23);
                    assert_eq!(metadata.index(), 11);
                    assert_eq!(metadata.old_index(), -9);
                    assert_eq!(metadata.old_uniq(), 37);
                    assert_eq!(metadata.new_uniq(), Some(&[0xa5; 16]));
                    assert_eq!(metadata.environment_len(), 1);
                    assert_eq!(metadata.kind(), FunKind::Local);
                })
                .unwrap()
                .unwrap();
            tuple
                .with_tuple_element(3, |missing_digest| {
                    let metadata = missing_digest.fun_metadata().unwrap().unwrap();
                    assert_eq!(metadata.new_uniq(), None);
                    assert_eq!(metadata.module().atom().as_str(), "loaded_fun");
                    assert_eq!(metadata.function().atom().as_str(), "-run/1-fun-0-");
                    assert_eq!(metadata.creator(), Some(&creator));
                    assert_eq!(metadata.arity(), 1);
                    assert_eq!(metadata.fun_label(), 24);
                    assert_eq!(metadata.index(), 12);
                    assert_eq!(metadata.old_index(), -17);
                    assert_eq!(metadata.old_uniq(), 99);
                    assert_eq!(metadata.environment_len(), 1);
                    assert_eq!(metadata.kind(), FunKind::Local);
                    assert_eq!(missing_digest.callable_arity().unwrap(), Some(1));
                })
                .unwrap()
                .unwrap();
        })
        .unwrap();
    // Exhausted fun slots grow once, then the existing checked tail
    // writer preserves both retained roots and captured physical aliases.
    let mut retained = vec![commit.exported_root];
    for index in 0..2 {
        let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
            let captured = builder.existing(roots.get(0).unwrap())?;
            let fun = builder.loaded_local_fun(
                Atom::from_utf8(b"loaded_fun").unwrap(),
                Atom::from_utf8(b"-run/1-fun-0-").unwrap(),
                creator.clone(),
                1,
                23,
                11,
                -9,
                37,
                Some([0xa5; 16]),
                &[captured, captured],
            )?;
            builder.select_result(fun)
        })
        .unwrap()
        .prepare_same_vm_process_term_build(
            |atom| -> Result<AtomIndex, core::convert::Infallible> {
                Ok(atom_registry::intern_atom(&atom))
            },
            TermBuildRootMap::from_complete_inventory_ordinals(retained.len(), Box::new([0]))
                .unwrap(),
        )
        .unwrap();
        let identity = owner.owner_identity().unwrap();
        let prior_roots = retained.clone();
        let appended = owner
            .install_prepared_term_build(
                &domain.lease,
                retained.into_boxed_slice(),
                RegionSetFragmentInstallVHeapBase::default(),
                plan,
            )
            .unwrap();
        if index == 0 {
            retained = appended.rewritten_existing_roots.unwrap().into_vec();
            assert!(LiveB5Source::open(&owner).unwrap().descriptor.cold_capacity > 5);
        } else {
            assert!(appended.rewritten_existing_roots.is_none());
            assert_eq!(owner.owner_identity().unwrap(), identity);
            retained = prior_roots;
        }
        let projection = owner_projection_state(&owner);
        let unchanged = [ExecutionWord::small(71).unwrap(); 3];
        let mut wrong_length = unchanged;
        assert!(matches!(
            owner.project_owner_fun_environment_into(appended.exported_root, &mut wrong_length),
            Err(RegionSetTermProjectionRejection::TraversalControlMismatch)
        ));
        assert_eq!(wrong_length, unchanged);
        assert_eq!(owner_projection_state(&owner), projection);
        let unchanged = [ExecutionWord::small(73).unwrap(); 2];
        let mut nonfun_output = unchanged;
        assert!(
            !owner
                .project_owner_fun_environment_into(retained[0], &mut nonfun_output)
                .unwrap()
        );
        assert_eq!(nonfun_output, unchanged);
        assert_eq!(owner_projection_state(&owner), projection);
        let mut environment = [ExecutionWord::small(0).unwrap(); 2];
        assert!(
            owner
                .project_owner_fun_environment_into(appended.exported_root, &mut environment)
                .unwrap()
        );
        assert_eq!(environment, [retained[0], retained[0]]);
        assert_eq!(owner_projection_state(&owner), projection);
        owner
            .with_owner_term_ref(retained[0], |tuple| {
                tuple
                    .with_tuple_element(2, |fun| {
                        assert_eq!(fun.fun_metadata().unwrap().unwrap().fun_label(), 23);
                    })
                    .unwrap()
                    .unwrap();
            })
            .unwrap();
        retained.push(appended.exported_root);
    }
    owner.close();
}

#[test]
fn lexical_map_list_visits_hybrid_base_and_overlay_after_collection() {
    let domain = Domain::new();
    let base_key = atom("base_sources").atom().clone();
    let overlay_key = atom("slist").atom().clone();
    let mut input = direct_input(2, DirectStartShape::Cons);
    input.words[0] = ObjectStorageWord::execution(ExecutionWord::small(65).unwrap());
    let mut base_owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: input,
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 0,
        },
    )
    .unwrap();
    let base_list = base_owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Cons)
        .unwrap();
    let detached = base_owner
        .detach_fragment_root_batch(&domain.lease, &[base_list])
        .unwrap();
    let shared = detached.fragment.into_shared().unwrap();
    let base_value =
        PersistentRoot::from_fragment_group(shared.publish_roots().unwrap(), 0).unwrap();
    drop(shared);
    base_owner.close();
    let store = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domain.vm.clone(),
            vec![(
                PersistentRoot::inline(PortableImmediate::atom(base_key.clone())),
                base_value,
            )],
        )
        .unwrap(),
    );
    let hash = store
        .map_update_hash_for_test(&PersistentRoot::inline(PortableImmediate::atom(
            overlay_key.clone(),
        )))
        .unwrap();
    let mut input = direct_input(2, DirectStartShape::Cons);
    input.words[0] = ObjectStorageWord::execution(ExecutionWord::small(66).unwrap());
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: input,
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![Some(ResidentDescriptorInput::MapOrigin(
                ResidentMapOriginDescriptor::new([
                    ExecutionWord::atom(atom_registry::intern_atom(&overlay_key).index()).unwrap(),
                    ExecutionWord::nil(),
                ]),
            ))]
            .into_boxed_slice(),
            hamt_descriptors: vec![hybrid_hamt_descriptor_for_store_origin_hash(
                store, 1, 1, hash,
            )]
            .into_boxed_slice(),
            descriptor_capacity: 2,
        },
    )
    .unwrap();
    let overlay_list = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Cons)
        .unwrap();
    owner
        .overwrite_descriptor_child_for_test(NonZeroU32::new(1).unwrap(), 1, overlay_list)
        .unwrap();
    let mut roots = [external_word(2)];
    for collect in [false, true] {
        if collect {
            owner
                .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Full, &mut roots)
                .unwrap();
        }
        for (key, expected) in [(&base_key, 65), (&overlay_key, 66)] {
            owner
                .with_owner_term_ref(roots[0], |map| {
                    let mut observed = Vec::new();
                    assert_eq!(
                        map.visit_atom_map_list(key, 4, |field| {
                            observed.push(field);
                            true
                        })
                        .unwrap(),
                        Some(RegionSetListVisit::Proper { elements: 1 })
                    );
                    assert_eq!(observed, vec![LexicalBoundedMapField::Small(expected)]);
                    assert_eq!(
                        map.atom_map_iodata(key).unwrap(),
                        Some(vec![expected as u8])
                    );
                })
                .unwrap();
        }
    }
    owner.close();
}

#[test]
fn lexical_list_visit_and_selected_walk_report_an_exact_cycle() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: direct_input(6, DirectStartShape::Cons),
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 0,
        },
    )
    .unwrap();
    let first = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Cons)
        .unwrap();
    let second = owner
        .direct_execution_word_for_test(DirectSpace::Young, 2, DirectKind::Cons)
        .unwrap();
    let third = owner
        .direct_execution_word_for_test(DirectSpace::Young, 4, DirectKind::Cons)
        .unwrap();
    owner
        .overwrite_direct_execution_for_test(DirectSpace::Young, 1, second)
        .unwrap();
    owner
        .overwrite_direct_execution_for_test(DirectSpace::Young, 3, third)
        .unwrap();
    owner
        .overwrite_direct_execution_for_test(
            DirectSpace::Young,
            5,
            ExecutionWord::small(99).unwrap(),
        )
        .unwrap();

    owner
        .with_owner_term_ref(first, |list| {
            let mut tail = None;
            let visit = list
                .visit_list(8, |item| {
                    if let RegionSetListItem::ImproperTail(value) = item {
                        tail = value.as_small();
                    }
                    true
                })
                .unwrap();
            assert_eq!(visit, RegionSetListVisit::Improper { elements: 3 });
            assert_eq!(tail, Some(99));
        })
        .unwrap();

    owner
        .overwrite_direct_execution_for_test(DirectSpace::Young, 5, first)
        .unwrap();
    owner
        .with_owner_term_ref(first, |list| {
            let mut visits = 0usize;
            let visit = list
                .visit_list(usize::MAX, |item| {
                    assert!(matches!(item, RegionSetListItem::Element(_)));
                    visits += 1;
                    true
                })
                .unwrap();
            assert_eq!(visit, RegionSetListVisit::Cycle { elements: 3 });
            assert_eq!(visits, 3);

            let walk = list
                .walk_selected(|event| match event {
                    RegionSetTermWalkEvent::Enter { value, .. } => {
                        if value.with_cons(|_, _| ()).unwrap().is_some() {
                            RegionSetTermWalkControl::ListCell
                        } else {
                            RegionSetTermWalkControl::Skip
                        }
                    }
                    RegionSetTermWalkEvent::Leave { .. } => RegionSetTermWalkControl::Skip,
                })
                .unwrap();
            assert_eq!(walk, RegionSetTermWalkVisit::Cycle { entered: 7 });
        })
        .unwrap();
    owner.close();
}

#[test]
fn direct_identity_admission_refusal_retries_and_fragment_copy_retains_vm_nodes() {
    let domain = Domain::new();
    let node = Atom::known("storage-qualified@identity.test");
    let pid = Pid::external(erly_symbols::Pid::new(node.clone(), 7, 3, 41));
    let port = Port::external(erly_symbols::Port::new(node.clone(), 29, 41));
    let reference = Ref::external(erly_symbols::Ref::new(node.clone(), 41, &[5, 6, 7]).unwrap());
    let payload = MagicPayload::new(Arc::new(17_u64));
    let normalized_creator = domain.vm.mint_pid(0, 0).unwrap();
    let plan = || {
        PreparedTermBuildPlan::build(0, |builder, _| {
            let pid_term = builder.pid(pid.clone())?;
            let port_term = builder.port(port.clone())?;
            let reference_term = builder.reference(reference.clone())?;
            let magic = builder.magic_reference(reference.clone(), payload.clone())?;
            let captured = builder.small(19)?;
            let fun = builder.local_fun(
                Atom::known("qualified_fun"),
                normalized_creator.clone(),
                1,
                7,
                5,
                91,
                [0x5a; 16],
                &[captured],
            )?;
            let result = builder.tuple(&[pid_term, port_term, reference_term, magic, fun])?;
            builder.select_result(result)
        })
        .unwrap()
        .prepare_same_vm_process_term_build(
            |atom| -> Result<AtomIndex, core::convert::Infallible> {
                Ok(atom_registry::intern_atom(&atom))
            },
            TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
        )
        .unwrap()
    };
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let before = owner_projection_state(&owner);
    domain.vm.fail_next_node_identity_admission();
    let refusal = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan(),
        )
        .unwrap_err();
    assert_eq!(refusal, RegionSetTermBuildRejection::Allocation);
    assert_eq!(owner_projection_state(&owner), before);
    assert_eq!(domain.vm.retained_node_identity_count(&node), 0);
    let commit = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan(),
        )
        .unwrap();
    // Pid, port, ordinary ref, and magic ref retain one VM membership each.
    // The accepted fun creator is normalized Internal; context-free source
    // clones retain no external membership.
    assert_eq!(domain.vm.retained_node_identity_count(&node), 4);
    let detached = owner
        .detach_fragment_root_batch(&domain.lease, &[commit.exported_root])
        .unwrap();
    owner.close();
    assert_eq!(domain.vm.retained_node_identity_count(&node), 4);
    let mut receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let received = receiver
        .install_fragment_root_batch(
            &domain.lease,
            Box::new([]),
            detached.fragment,
            1,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    assert_eq!(domain.vm.retained_node_identity_count(&node), 4);
    let mut pid_root = ExecutionWord::nil();
    assert!(
        receiver
            .project_owner_tuple_element_into(received.exported_roots[0], 0, &mut pid_root)
            .unwrap()
    );
    assert_resident_pid(&receiver, pid_root, &pid);
    receiver.close();
    assert_eq!(domain.vm.retained_node_identity_count(&node), 0);
}

#[test]
fn rootless_pid_append_preserves_capacity_miss_and_exact_domain() {
    fn plan(pid: Pid) -> PreparedTermBuild {
        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let pid = builder.pid(pid)?;
            builder.select_result(pid)
        })
        .unwrap();
        assert!(plan.is_rootless_pid_build());
        plan.prepare_same_vm_process_term_build_with_transient_pins(
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            0,
            0,
        )
        .unwrap()
    }
    let domain = Domain::new();
    let foreign = Domain::new();
    let pid = domain.vm.mint_pid(41, 7).unwrap();
    let mut owner = RegionSetOwner::build(&domain.lease, FreshB5Input::empty()).unwrap();
    let before = owner_projection_state(&owner);
    let pending = match owner.try_install_prepared_rootless_pid_build(
        &domain.lease,
        plan(pid.clone()),
        RegionSetFragmentInstallVHeapBase::default(),
    ) {
        Ok(Err(plan)) => plan,
        _ => panic!("an empty owner returns the exact PID plan for complete-root growth"),
    };
    assert_eq!(owner_projection_state(&owner), before);
    assert!(matches!(
        owner.try_install_prepared_rootless_pid_build(
            &domain.lease,
            plan(foreign.vm.mint_pid(41, 7).unwrap()),
            RegionSetFragmentInstallVHeapBase::default(),
        ),
        Err((_, RegionSetTermBuildRejection::PidIdentity))
    ));
    assert_eq!(owner_projection_state(&owner), before);
    assert!(matches!(
        owner.try_install_prepared_rootless_pid_build(
            &foreign.lease,
            plan(pid.clone()),
            RegionSetFragmentInstallVHeapBase::default(),
        ),
        Err((_, RegionSetTermBuildRejection::TermDomain(_)))
    ));
    assert_eq!(owner_projection_state(&owner), before);
    let built = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            pending,
        )
        .unwrap();
    assert_resident_pid(&owner, built.exported_root, &pid);
    let descriptor = owner_projection_state(&owner).descriptor;
    let grown = owner
        .grow_stopped(
            Box::new([built.exported_root]),
            B5Growth {
                young_capacity: descriptor.young_capacity,
                old_capacity: descriptor.old_capacity,
                cold_capacity: descriptor.cold_capacity + 2,
            },
        )
        .ok()
        .expect("complete PID roots preserve identity during growth");
    owner = grown.owner;
    let before = owner_projection_state(&owner);
    let commit = match owner.try_install_prepared_rootless_pid_build(
        &domain.lease,
        plan(pid.clone()),
        RegionSetFragmentInstallVHeapBase::default(),
    ) {
        Ok(Ok(commit)) => commit,
        _ => panic!("reserved PID record capacity appends without inventory"),
    };
    assert!(commit.rewritten_existing_roots.is_none());
    assert_eq!(
        owner_projection_state(&owner).base_address,
        before.base_address
    );
    assert_resident_pid(&owner, grown.roots[0], &pid);
    assert_resident_pid(&owner, commit.exported_root, &pid);
    owner.close();
}

#[test]
fn direct_term_builder_preserves_local_and_external_pid_identity_with_root_relocation() {
    let domain = Domain::new();
    let local = domain.vm.mint_pid(41, 7).unwrap();
    let node = NodeName::parse("builder-pid@identity.test").unwrap();
    let creation = 61;
    let external = Pid::external_with_lease(
        erly_symbols::Pid::new(Atom::known(node.as_str()), 73, 79, creation),
        ExternalNodeLease::acquire(node, creation),
    );
    let port = domain.vm.mint_port(83).unwrap();
    let reference = domain.vm.mint_ref_words(&[89, 97, 101]).unwrap();
    let alias = domain.vm.mint_pid_ref([17, 1 << 16, 0, 0x43, 0]).unwrap();
    let mut owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let stale = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let before = owner_projection_state(&owner);
    let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
        let existing = builder.existing(roots.get(0).unwrap())?;
        let local = builder.pid(local.clone())?;
        let external = builder.pid(external.clone())?;
        let port = builder.port(port.clone())?;
        let reference = builder.reference(reference.clone())?;
        let alias = builder.reference(alias.clone())?;
        let result = builder.tuple(&[existing, local, external, port, reference, alias])?;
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
            Box::new([stale]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap();
    assert_eq!(commit.constructed_objects, 6);
    assert_eq!(commit.constructed_words, 7);
    assert_eq!(commit.allocation_words, 7 + 4 + 3 + 4);
    assert_eq!(
        owner_projection_state(&owner).descriptor.cold_len,
        before.descriptor.cold_len + 5
    );
    let rewritten = commit.rewritten_existing_roots.as_ref().unwrap()[0];
    let identity = owner.root_scan_identity(&domain.lease).unwrap();
    owner
        .shallow_validate_root_word(&identity, rewritten)
        .unwrap();
    assert!(owner.shallow_validate_root_word(&identity, stale).is_err());

    let mut local_root = ExecutionWord::nil();
    let mut external_root = ExecutionWord::nil();
    assert!(
        owner
            .project_owner_tuple_element_into(commit.exported_root, 1, &mut local_root)
            .unwrap()
    );
    assert!(
        owner
            .project_owner_tuple_element_into(commit.exported_root, 2, &mut external_root)
            .unwrap()
    );
    assert_resident_pid(&owner, local_root, &local);
    assert_resident_pid(&owner, external_root, &external);
    let detached = owner
        .detach_fragment_root_batch(&domain.lease, &[external_root])
        .unwrap();
    let mut receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let imported = receiver
        .install_fragment_root_batch(
            &domain.lease,
            Box::new([]),
            detached.fragment,
            1,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    assert_eq!(imported.report.imported_allocation_words, 4);
    assert_resident_pid(&receiver, imported.exported_roots[0], &external);
    receiver.close();

    let callbacks = Cell::new(0_usize);
    for (root, expected) in [(local_root, &local), (external_root, &external)] {
        owner
            .with_term_ref(&domain.lease, root, |value| {
                assert_eq!(
                    value
                        .with_pid(|pid| {
                            callbacks.set(callbacks.get() + 1);
                            pid.clone()
                        })
                        .unwrap(),
                    Some(expected.clone())
                );
            })
            .unwrap();
    }
    for index in [3, 4, 5] {
        let mut root = ExecutionWord::nil();
        assert!(
            owner
                .project_owner_tuple_element_into(commit.exported_root, index, &mut root)
                .unwrap()
        );
        let before = callbacks.get();
        owner
            .with_term_ref(&domain.lease, root, |value| {
                assert_eq!(
                    value
                        .with_pid(|_| callbacks.set(callbacks.get() + 1))
                        .unwrap(),
                    None
                );
            })
            .unwrap();
        assert_eq!(callbacks.get(), before);
    }
    let before = callbacks.get();
    assert!(
        owner
            .with_term_ref(&domain.lease, stale, |_| callbacks.set(callbacks.get() + 1))
            .is_err()
    );
    assert_eq!(callbacks.get(), before);

    let foreign = Domain::new();
    let foreign_owner = RegionSetOwner::build_empty(&foreign.lease).unwrap();
    assert!(
        foreign_owner
            .with_term_ref(&foreign.lease, local_root, |_| callbacks
                .set(callbacks.get() + 1))
            .is_err()
    );
    assert_eq!(callbacks.get(), before);
    foreign_owner.close();
    owner.close();
}

#[test]
fn direct_identity_builders_preserve_otp_shapes_aliases_and_resource_identity() {
    let domain = Domain::new();
    assert!(domain.vm.mint_ref_words(&[]).is_err());
    assert!(domain.vm.mint_ref_words(&[1, 2, 3, 4, 5, 6]).is_err());
    assert!(domain.vm.mint_port(1_u64 << 60).is_err());
    let local_ref = domain.vm.mint_ref_words(&[1]).unwrap();
    let alias_ref = domain.vm.mint_pid_ref([17, 1 << 16, 0, 0x43, 0]).unwrap();
    let external_node = NodeName::parse("builder-identities@identity.test").unwrap();
    let external_atom = Atom::known(external_node.as_str());
    let external_creation = 67;
    let external_lease = ExternalNodeLease::acquire(external_node, external_creation);
    let external_ref = Ref::external_with_lease(
        erly_symbols::Ref::new(
            external_atom.clone(),
            external_creation,
            &[7, 11, 13, 17, 19],
        )
        .unwrap(),
        external_lease.clone(),
    );
    let local_port = domain.vm.mint_port((1_u64 << 60) - 1).unwrap();
    let external_port = Port::external_with_lease(
        erly_symbols::Port::new(external_atom, u64::MAX, external_creation),
        external_lease,
    );
    let local_pid = domain.vm.mint_pid(41, 7).unwrap();
    let (resource, close_calls, drops) = resource_fixture(None);
    let resource_survivor = resource.clone();

    let mut owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let stale = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
        let existing = builder.existing(roots.get(0).unwrap())?;
        let down = builder.atom(Atom::known("DOWN"))?;
        let process = builder.atom(Atom::known("process"))?;
        let reason = builder.atom(Atom::known("normal"))?;
        let local_ref = builder.reference(local_ref.clone())?;
        let alias_ref = builder.reference(alias_ref.clone())?;
        let external_ref = builder.reference(external_ref.clone())?;
        let local_port = builder.port(local_port.clone())?;
        let external_port = builder.port(external_port.clone())?;
        let pid = builder.pid(local_pid.clone())?;
        let resource = builder.resource(resource)?;
        let down = builder.tuple(&[down, local_ref, process, pid, reason])?;
        let port_message = builder.tuple(&[local_port, external_port, resource])?;
        let aliases = builder.tuple(&[alias_ref, alias_ref, external_ref])?;
        let result = builder.tuple(&[existing, down, port_message, aliases])?;
        builder.select_result(result)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([0])).unwrap(),
    )
    .unwrap();
    let commit = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([stale]),
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 71,
                old_binary_words: 73,
            },
            plan,
        )
        .unwrap();
    assert_eq!(commit.constructed_words, 19);
    assert_eq!(commit.allocation_words, 19 + 3 + 4 + 6 + 4);
    assert_eq!(commit.replacement_young_binary_words, 71);
    assert_eq!(commit.replacement_old_binary_words, 73);
    let identity = owner.root_scan_identity(&domain.lease).unwrap();
    assert!(owner.shallow_validate_root_word(&identity, stale).is_err());
    owner
        .shallow_validate_root_word(
            &identity,
            commit.rewritten_existing_roots.as_ref().unwrap()[0],
        )
        .unwrap();

    let mut down = ExecutionWord::nil();
    let mut port_message = ExecutionWord::nil();
    let mut aliases = ExecutionWord::nil();
    assert!(
        owner
            .project_owner_tuple_element_into(commit.exported_root, 1, &mut down)
            .unwrap()
    );
    assert!(
        owner
            .project_owner_tuple_element_into(commit.exported_root, 2, &mut port_message)
            .unwrap()
    );
    assert!(
        owner
            .project_owner_tuple_element_into(commit.exported_root, 3, &mut aliases)
            .unwrap()
    );
    let mut built_local_ref = ExecutionWord::nil();
    let mut built_pid = ExecutionWord::nil();
    owner
        .project_owner_tuple_element_into(down, 1, &mut built_local_ref)
        .unwrap();
    owner
        .project_owner_tuple_element_into(down, 3, &mut built_pid)
        .unwrap();
    assert_resident_ref(&owner, built_local_ref, &local_ref);
    assert_resident_pid(&owner, built_pid, &local_pid);
    let mut built_local_port = ExecutionWord::nil();
    let mut built_external_port = ExecutionWord::nil();
    let mut built_resource = ExecutionWord::nil();
    owner
        .project_owner_tuple_element_into(port_message, 0, &mut built_local_port)
        .unwrap();
    owner
        .project_owner_tuple_element_into(port_message, 1, &mut built_external_port)
        .unwrap();
    owner
        .project_owner_tuple_element_into(port_message, 2, &mut built_resource)
        .unwrap();
    assert_resident_port(&owner, built_local_port, &local_port);
    assert_resident_port(&owner, built_external_port, &external_port);
    assert_resident_resource(&owner, built_resource, &resource_survivor);
    let mut alias_left = ExecutionWord::nil();
    let mut alias_right = ExecutionWord::nil();
    let mut built_external_ref = ExecutionWord::nil();
    owner
        .project_owner_tuple_element_into(aliases, 0, &mut alias_left)
        .unwrap();
    owner
        .project_owner_tuple_element_into(aliases, 1, &mut alias_right)
        .unwrap();
    owner
        .project_owner_tuple_element_into(aliases, 2, &mut built_external_ref)
        .unwrap();
    assert_eq!(alias_left, alias_right);
    assert_resident_ref(&owner, alias_left, &alias_ref);
    assert_resident_ref(&owner, built_external_ref, &external_ref);
    assert_eq!(close_calls.load(Ordering::SeqCst), 0);
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    let before_relocation = owner_projection_state(&owner);
    let relocated = owner
        .grow_stopped(
            Box::new([
                commit.rewritten_existing_roots.as_ref().unwrap()[0],
                commit.exported_root,
            ]),
            B5Growth {
                young_capacity: before_relocation.descriptor.young_capacity + 1,
                old_capacity: before_relocation.descriptor.old_capacity + 1,
                cold_capacity: before_relocation.descriptor.cold_capacity + 1,
            },
        )
        .ok()
        .expect("a built identity graph relocates with its complete roots");
    owner = relocated.owner;
    let relocated_result = relocated.roots[1];
    let mut relocated_message = ExecutionWord::nil();
    let mut relocated_resource = ExecutionWord::nil();
    owner
        .project_owner_tuple_element_into(relocated_result, 2, &mut relocated_message)
        .unwrap();
    owner
        .project_owner_tuple_element_into(relocated_message, 2, &mut relocated_resource)
        .unwrap();
    assert_resident_resource(&owner, relocated_resource, &resource_survivor);
    owner.close();
    assert_eq!(close_calls.load(Ordering::SeqCst), 0);
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    drop(resource_survivor);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

#[test]
fn direct_foreign_ref_and_port_rejection_preserves_owner_and_roots() {
    for family in [0, 1] {
        let domain = Domain::new();
        let foreign = Domain::new();
        let mut owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
        let root = owner
            .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
            .unwrap();
        let before = owner_projection_state(&owner);
        let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
            let existing = builder.existing(roots.get(0).unwrap())?;
            let identity = if family == 0 {
                builder.reference(foreign.vm.mint_ref_words(&[23]).unwrap())?
            } else {
                builder.port(foreign.vm.mint_port(29).unwrap())?
            };
            let result = builder.tuple(&[existing, identity])?;
            builder.select_result(result)
        })
        .unwrap()
        .prepare_same_vm_process_term_build(
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([0])).unwrap(),
        )
        .unwrap();
        assert_eq!(
            owner
                .install_prepared_term_build(
                    &domain.lease,
                    Box::new([root]),
                    RegionSetFragmentInstallVHeapBase::default(),
                    plan,
                )
                .unwrap_err(),
            if family == 0 {
                RegionSetTermBuildRejection::RefIdentity
            } else {
                RegionSetTermBuildRejection::PortIdentity
            }
        );
        assert_eq!(owner_projection_state(&owner), before);
        let identity = owner.root_scan_identity(&domain.lease).unwrap();
        owner.shallow_validate_root_word(&identity, root).unwrap();
        owner.close();
    }
}

#[test]
fn direct_foreign_pid_build_rejection_preserves_owner_and_roots() {
    let domain = Domain::new();
    let foreign = Domain::new();
    let mut owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let root = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let before = owner_projection_state(&owner);

    let foreign_plan = PreparedTermBuildPlan::build(1, |builder, roots| {
        let existing = builder.existing(roots.get(0).unwrap())?;
        let pid = builder.pid(foreign.vm.mint_pid(43, 11).unwrap())?;
        let result = builder.tuple(&[existing, pid])?;
        builder.select_result(result)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([0])).unwrap(),
    )
    .unwrap();
    assert_eq!(
        owner
            .install_prepared_term_build(
                &domain.lease,
                Box::new([root]),
                RegionSetFragmentInstallVHeapBase::default(),
                foreign_plan,
            )
            .unwrap_err(),
        RegionSetTermBuildRejection::PidIdentity
    );
    assert_eq!(owner_projection_state(&owner), before);
    let identity = owner.root_scan_identity(&domain.lease).unwrap();
    owner.shallow_validate_root_word(&identity, root).unwrap();
    owner.close();
}

#[test]
fn socket_message_iov_prefix_counts_empty_cells_and_checks_only_immediate_tail() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let nil = builder.nil()?;
        let empty = builder.binary(OwnedBinaryBytes::from_vec(Vec::new()))?;
        let byte = builder.binary(OwnedBinaryBytes::from_vec(vec![b'x']))?;
        let bad = builder.atom(Atom::known("bad"))?;
        let partial =
            builder.bitstring(OwnedBitstringBytes::try_from_vec(vec![0x80], 1).unwrap())?;

        let proper_tail = builder.cons(byte, nil)?;
        let proper = builder.cons(empty, proper_tail)?;
        let proper_map = builder.ordered_atom_map(&[(Atom::known("iov"), proper)])?;

        let unread_bad_tail = builder.cons(bad, nil)?;
        let capped_tail = builder.cons(empty, unread_bad_tail)?;
        let capped = builder.cons(byte, capped_tail)?;
        let capped_map = builder.ordered_atom_map(&[(Atom::known("iov"), capped)])?;

        let improper_tail = builder.cons(empty, bad)?;
        let improper = builder.cons(byte, improper_tail)?;
        let improper_map = builder.ordered_atom_map(&[(Atom::known("iov"), improper)])?;

        let nonbinary = builder.cons(bad, nil)?;
        let nonbinary_map = builder.ordered_atom_map(&[(Atom::known("iov"), nonbinary)])?;

        let nonwhole = builder.cons(partial, nil)?;
        let nonwhole_map = builder.ordered_atom_map(&[(Atom::known("iov"), nonwhole)])?;

        let cases = builder.tuple(&[
            proper_map,
            capped_map,
            improper_map,
            nonbinary_map,
            nonwhole_map,
        ])?;
        builder.select_result(cases)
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
    let inspect = |index, max_cells| {
        owner
            .with_owner_term_ref(commit.exported_root, |cases| {
                cases.with_tuple_element(index, |message| {
                    message.socket_message_iov_prefix(max_cells)
                })
            })
            .unwrap()
            .unwrap()
            .unwrap()
            .unwrap()
    };

    assert_eq!(
        inspect(0, 1),
        LexicalSocketField::Value(LexicalSocketIovPrefix {
            chunks: Vec::new(),
            byte_len: 0,
            has_tail: true,
        })
    );
    assert_eq!(
        inspect(0, 2),
        LexicalSocketField::Value(LexicalSocketIovPrefix {
            chunks: vec![vec![b'x']],
            byte_len: 1,
            has_tail: false,
        })
    );
    assert_eq!(
        inspect(1, 2),
        LexicalSocketField::Value(LexicalSocketIovPrefix {
            chunks: vec![vec![b'x']],
            byte_len: 1,
            has_tail: true,
        })
    );
    for (index, max_cells) in [(1, 3), (2, 2), (3, 1), (4, 1)] {
        assert_eq!(inspect(index, max_cells), LexicalSocketField::Invalid);
    }
    owner.close();
}

#[test]
fn direct_ordered_atom_map_links_rewritten_aliases_and_rejects_faults_atomically() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let existing = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
        let addr = builder.small(17)?;
        let existing = builder.existing(roots.get(0).unwrap())?;
        let protocol = builder.atom(Atom::known("tcp"))?;
        let address_info = builder.ordered_atom_map(&[
            (Atom::known("addr"), addr),
            (Atom::known("family"), existing),
            (Atom::known("protocol"), protocol),
        ])?;
        let aliases = builder.tuple(&[address_info, address_info])?;
        builder.select_result(aliases)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([0])).unwrap(),
    )
    .unwrap();
    let commit = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([existing]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap();
    assert_eq!(commit.constructed_objects, 2);
    assert_eq!(commit.constructed_words, 3);
    let source = LiveB5Source::open(&owner).unwrap();
    assert_eq!(source.descriptor.cold_len, 3);
    drop(source);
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
                .with_tuple_element(0, |map| {
                    let DecodedExecutionWord::External(reference) = map.word.decode().unwrap()
                    else {
                        panic!("an ordered atom map is one resident descriptor");
                    };
                    let descriptor = owner
                        .descriptor_reference(NonZeroU32::new(reference.owner_slot()).unwrap())
                        .unwrap();
                    let ResidentDescriptorView::FlatMap(map) =
                        owner.project_descriptor(descriptor).unwrap()
                    else {
                        panic!("the ordered atom map uses the flat-map authority");
                    };
                    assert_eq!(map.pair_count, 3);
                    assert_eq!(map.order, FlatMapPhysicalOrder::CanonicalAtBuild);
                    assert_eq!(map.children.slots.len(), 6);
                    for (index, name) in ["addr", "family", "protocol"].into_iter().enumerate() {
                        assert_eq!(
                            map.children.slots[index * 2].decode().unwrap(),
                            DecodedExecutionWord::Atom(
                                atom_registry::intern_atom(&Atom::known(name)).index()
                            )
                        );
                    }
                    assert_eq!(
                        map.children.slots[1].decode().unwrap(),
                        DecodedExecutionWord::Small(17)
                    );
                    assert_eq!(
                        map.children.slots[3],
                        commit.rewritten_existing_roots.as_ref().unwrap()[0]
                    );
                })
                .unwrap()
                .unwrap();
        })
        .unwrap();

    let before = owner_projection_state(&owner);
    for keys in [["family", "family"], ["protocol", "addr"]] {
        let rejection = match PreparedTermBuildPlan::build(0, |builder, roots| {
            assert!(roots.is_empty());
            let left = builder.small(1)?;
            let right = builder.small(2)?;
            let map = builder
                .ordered_atom_map(&[(Atom::known(keys[0]), left), (Atom::known(keys[1]), right)])?;
            builder.select_result(map)
        }) {
            Ok(_) => panic!("noncanonical atom keys must reject"),
            Err(rejection) => rejection,
        };
        assert_eq!(rejection, RegionSetTermBuildRejection::FlatMapKeyOrder);
        assert_eq!(owner_projection_state(&owner), before);
    }

    arm_exact_box_overcapacity_fault();
    let rejection = match PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let addr = builder.small(1)?;
        let family = builder.atom(Atom::known("inet"))?;
        let map = builder
            .ordered_atom_map(&[(Atom::known("addr"), addr), (Atom::known("family"), family)])?;
        builder.select_result(map)
    }) {
        Ok(_) => panic!("the injected exact-plan allocation must reject"),
        Err(rejection) => rejection,
    };
    assert_eq!(rejection, RegionSetTermBuildRejection::Allocation);
    assert_eq!(owner_projection_state(&owner), before);
    owner.close();
}

/// Pinned OTP 29.0.5 `maps:from_list/1` keeps exact integer and float
/// keys distinct, orders every integer before every float, orders `-0.0`
/// before `+0.0`, and lets the last exact duplicate win. The default
/// `Term::map_from_pairs` oracle pins the same vector in `term.rs`; this
/// selected build-plan test runs through the shared exact semantic kernel.
#[test]
fn canonical_map_orders_exact_numeric_keys_and_collapses_last_duplicate() {
    let budget =
        CanonicalMapBuildBudget::new(8, 64, 1_000_000, MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES);
    let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let atom_b = builder.atom(Atom::known("b"))?;
        let atom_a = builder.atom(Atom::known("a"))?;
        let integer = builder.small(1)?;
        let float = builder.float(1.0)?;
        let negative_zero = builder.float(-0.0)?;
        let positive_zero = builder.float(0.0)?;
        let first = builder.small(10)?;
        let float_value = builder.small(20)?;
        let integer_value = builder.small(30)?;
        let atom_a_value = builder.small(40)?;
        let last = builder.small(50)?;
        let positive_zero_value = builder.small(60)?;
        let negative_zero_value = builder.small(70)?;
        let map = builder.canonical_map(
            &[
                (atom_b, first),
                (float, float_value),
                (integer, integer_value),
                (atom_a, atom_a_value),
                (atom_b, last),
                (positive_zero, positive_zero_value),
                (negative_zero, negative_zero_value),
            ],
            budget,
        )?;
        builder.select_result(map)
    })
    .unwrap();

    let TermBuildValue::Node(map_node) = plan.values[plan.root] else {
        panic!("the selected result must be the canonical map node");
    };
    let TermBuildNode::FlatMap {
        pair_count,
        children,
    } = &plan.nodes[map_node]
    else {
        panic!("the canonical map must retain the flat-map descriptor family");
    };
    assert_eq!(*pair_count, 6);
    let key_kinds: Vec<_> = children
        .iter()
        .step_by(2)
        .map(|value| match &plan.values[*value] {
            TermBuildValue::Small(value) => format!("small:{value}"),
            TermBuildValue::Atom(atom) => format!("atom:{}", atom.as_str()),
            TermBuildValue::Node(node) => match plan.nodes[*node] {
                TermBuildNode::Float { bits } => format!("float:{bits:016x}"),
                _ => "node".to_owned(),
            },
            _ => "other".to_owned(),
        })
        .collect();
    assert_eq!(
        key_kinds,
        [
            "small:1".to_owned(),
            format!("float:{:016x}", (-0.0_f64).to_bits()),
            format!("float:{:016x}", 0.0_f64.to_bits()),
            format!("float:{:016x}", 1.0_f64.to_bits()),
            "atom:a".to_owned(),
            "atom:b".to_owned(),
        ]
    );
    assert!(matches!(
        plan.values[children[11]],
        TermBuildValue::Small(50)
    ));

    let pair_limit = match PreparedTermBuildPlan::build(0, |builder, _roots| {
        let left = builder.small(1)?;
        let right = builder.small(2)?;
        let value = builder.nil()?;
        let _ = builder.canonical_map(
            &[(left, value), (right, value)],
            CanonicalMapBuildBudget::new(1, 8, 1024, 1024),
        )?;
        Ok(())
    }) {
        Ok(_) => panic!("the pair budget must reject before plan publication"),
        Err(rejection) => rejection,
    };
    assert_eq!(pair_limit, RegionSetTermBuildRejection::Capacity);

    let compare_limit = match PreparedTermBuildPlan::build(0, |builder, _roots| {
        let left = builder.small(1)?;
        let right = builder.small(2)?;
        let value = builder.nil()?;
        let _ = builder.canonical_map(
            &[(left, value), (right, value)],
            CanonicalMapBuildBudget::new(2, 0, 1024, 1024),
        )?;
        Ok(())
    }) {
        Ok(_) => panic!("the comparison budget must reject before plan publication"),
        Err(rejection) => rejection,
    };
    assert_eq!(compare_limit, RegionSetTermBuildRejection::Capacity);

    let semantic_work_limit = match PreparedTermBuildPlan::build(0, |builder, _roots| {
        let left = builder.binary(OwnedBinaryBytes::from_vec(vec![0; 32]))?;
        let right = builder.binary(OwnedBinaryBytes::from_vec(vec![1; 32]))?;
        let value = builder.nil()?;
        let _ = builder.canonical_map(
            &[(left, value), (right, value)],
            CanonicalMapBuildBudget::new(2, 8, 8, 1024),
        )?;
        Ok(())
    }) {
        Ok(_) => panic!("the semantic-work budget must reject before plan publication"),
        Err(rejection) => rejection,
    };
    assert_eq!(semantic_work_limit, RegionSetTermBuildRejection::Capacity);
}

/// 15 distinct 30-byte keys need about 500 units of source census, so a
/// million-unit budget must admit them: one comparison inspects two keys, not
/// the whole map twice over.
#[test]
fn canonical_map_budget_charges_comparisons_by_key_not_by_map() {
    let budget = CanonicalMapBuildBudget::new(15, 128, 1_000_000, 1 << 20);
    let _plan = PreparedTermBuildPlan::build(0, |builder, _roots| {
        let value = builder.nil()?;
        let mut pairs = Vec::new();
        for key in 0..15u8 {
            pairs.push((
                builder.binary(OwnedBinaryBytes::from_vec(vec![key; 30]))?,
                value,
            ));
        }
        let map = builder.canonical_map(&pairs, budget)?;
        builder.select_result(map)
    })
    .expect("a small map must fit a million-unit semantic budget");

    let bytes: Vec<Vec<u8>> = (0..15u8).map(|key| vec![key; 30]).collect();
    let mut session = SelectedTermBuildSession::new();
    for key in &bytes {
        session
            .apply_bounded(SelectedTermBuildStep::Binary(key), 1_000)
            .unwrap();
        session
            .apply_bounded(SelectedTermBuildStep::Nil, 1_000)
            .unwrap();
    }
    while let SelectedTermBuildProgress::Pending { .. } = session
        .apply_bounded(
            SelectedTermBuildStep::Map {
                pair_count: 15,
                budget,
            },
            64,
        )
        .expect("the yielding builder must admit the same map")
    {}
}

#[test]
fn selected_term_build_session_yields_inside_canonical_map_comparisons() {
    let budget =
        CanonicalMapBuildBudget::new(8, 64, 1_000_000, MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES);
    let atom_b = Atom::known("b");
    let atom_a = Atom::known("a");
    let mut session = SelectedTermBuildSession::new();
    for step in [
        SelectedTermBuildStep::Atom(&atom_b),
        SelectedTermBuildStep::Small(10),
        SelectedTermBuildStep::Float(1.0),
        SelectedTermBuildStep::Small(20),
        SelectedTermBuildStep::Small(1),
        SelectedTermBuildStep::Small(30),
        SelectedTermBuildStep::Atom(&atom_a),
        SelectedTermBuildStep::Small(40),
        SelectedTermBuildStep::Atom(&atom_b),
        SelectedTermBuildStep::Small(50),
        SelectedTermBuildStep::Float(0.0),
        SelectedTermBuildStep::Small(60),
        SelectedTermBuildStep::Float(-0.0),
        SelectedTermBuildStep::Small(70),
    ] {
        assert!(matches!(
            session.apply_bounded(step, 3).unwrap(),
            SelectedTermBuildProgress::Complete { .. }
        ));
    }
    let mut paused_inside_comparison = false;
    loop {
        match session
            .apply_bounded(
                SelectedTermBuildStep::Map {
                    pair_count: 7,
                    budget,
                },
                3,
            )
            .unwrap()
        {
            SelectedTermBuildProgress::Pending { work } => {
                assert!((1..=3).contains(&work));
                paused_inside_comparison |= matches!(
                    session.pending.as_ref(),
                    Some(SelectedTermBuildPending::MapSort(
                        SelectedTermBuildMapSort {
                            phase: SelectedTermBuildMapPhase::Merge { .. }
                                | SelectedTermBuildMapPhase::Dedup { .. },
                            ..
                        }
                    ))
                );
            }
            SelectedTermBuildProgress::Complete { work } => {
                assert!((1..=3).contains(&work));
                break;
            }
        }
    }
    assert!(paused_inside_comparison);
    let plan = session.finish().unwrap();
    let TermBuildValue::Node(map_node) = plan.values[plan.root] else {
        panic!("selected plan must hold a canonical map");
    };
    let TermBuildNode::FlatMap {
        pair_count,
        children,
    } = &plan.nodes[map_node]
    else {
        panic!("selected plan must hold a flat map");
    };
    assert_eq!(*pair_count, 6);
    assert!(matches!(
        plan.values[children[11]],
        TermBuildValue::Small(50)
    ));
}

#[test]
fn selected_term_build_session_yields_inside_nested_map_source_census() {
    let mut session = SelectedTermBuildSession::new();
    for value in 0..128 {
        session
            .apply_bounded(SelectedTermBuildStep::Small(value), 7)
            .unwrap();
    }
    while matches!(
        session
            .apply_bounded(SelectedTermBuildStep::Tuple(128), 7)
            .unwrap(),
        SelectedTermBuildProgress::Pending { .. }
    ) {}
    for step in [
        SelectedTermBuildStep::Small(1),
        SelectedTermBuildStep::Small(0),
        SelectedTermBuildStep::Small(2),
    ] {
        session.apply_bounded(step, 7).unwrap();
    }
    let budget =
        CanonicalMapBuildBudget::new(2, 8, 1_000_000, MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES);
    let mut census_yields = 0;
    loop {
        let progress = session
            .apply_bounded(
                SelectedTermBuildStep::Map {
                    pair_count: 2,
                    budget,
                },
                7,
            )
            .unwrap();
        match progress {
            SelectedTermBuildProgress::Pending { work } => {
                assert!((1..=7).contains(&work));
                census_yields += usize::from(matches!(
                    session.pending.as_ref(),
                    Some(SelectedTermBuildPending::MapCensus(_))
                ));
            }
            SelectedTermBuildProgress::Complete { work } => {
                assert!((1..=7).contains(&work));
                break;
            }
        }
    }
    assert!(census_yields > 1);
    assert!(session.finish().is_ok());
}

#[test]
fn selected_map_census_preserves_unreachable_builder_value_budget() {
    let budget = CanonicalMapBuildBudget::new(1, 1, 50, 1024);
    let direct = PreparedTermBuildPlan::build(0, |builder, _roots| {
        for value in 0..100 {
            builder.small(value)?;
        }
        let key = builder.small(1)?;
        let value = builder.small(2)?;
        let map = builder.canonical_map(&[(key, value)], budget)?;
        builder.select_result(map)
    });
    assert_eq!(direct.err(), Some(RegionSetTermBuildRejection::Capacity));

    let mut session = SelectedTermBuildSession::new();
    for value in 0..100 {
        session
            .apply_bounded(SelectedTermBuildStep::Small(value), 7)
            .unwrap();
    }
    session
        .apply_bounded(SelectedTermBuildStep::Small(1), 7)
        .unwrap();
    session
        .apply_bounded(SelectedTermBuildStep::Small(2), 7)
        .unwrap();
    let rejection = match session.apply_bounded(
        SelectedTermBuildStep::Map {
            pair_count: 1,
            budget,
        },
        7,
    ) {
        Ok(_) => panic!("the selected census must retain the direct budget"),
        Err(rejection) => rejection,
    };
    assert_eq!(rejection, RegionSetTermBuildRejection::Capacity);
}

#[test]
fn destination_ordered_root_map_seals_exact_order_and_conserves_builder_on_allocation_fault() {
    let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let first_key = builder.small(1)?;
        let first_value = builder.atom(Atom::known("a"))?;
        let second_key = builder.float(1.0)?;
        let second_value = builder.atom(Atom::known("b"))?;
        let map = builder.canonical_map_from_destination_ordered_roots(&[
            (first_key, first_value),
            (second_key, second_value),
        ])?;
        builder.select_result(map)
    })
    .unwrap();
    let TermBuildValue::Node(map_node) = plan.values[plan.root] else {
        panic!("the selected result must be the destination-ordered map")
    };
    let TermBuildNode::FlatMap {
        pair_count,
        children,
    } = &plan.nodes[map_node]
    else {
        panic!("the selected result must use the flat-map descriptor")
    };
    assert_eq!(*pair_count, 2);
    assert!(matches!(plan.values[children[0]], TermBuildValue::Small(1)));
    assert!(matches!(
        plan.values[children[1]],
        TermBuildValue::Atom(ref atom) if atom.as_str() == "a"
    ));

    arm_exact_box_overcapacity_fault();
    let rejection = match PreparedTermBuildPlan::build(0, |builder, _roots| {
        let key = builder.small(1)?;
        let value = builder.nil()?;
        let _ = builder.canonical_map_from_destination_ordered_roots(&[(key, value)])?;
        Ok(())
    }) {
        Ok(_) => panic!("injected exact-box allocation rejection must escape"),
        Err(rejection) => rejection,
    };
    assert_eq!(rejection, RegionSetTermBuildRejection::Allocation);
}

#[test]
fn finite_float_plan_installs_exact_bits_and_rejects_nonfinite_inputs() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let expected = [-0.0_f64, 0.0_f64, 1.5_f64];
    let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let fields = [
            builder.float(expected[0])?,
            builder.float(expected[1])?,
            builder.float(expected[2])?,
        ];
        let tuple = builder.tuple(&fields)?;
        builder.select_result(tuple)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_atom| -> Result<AtomIndex, core::convert::Infallible> {
            unreachable!("the float-only plan contains no atoms")
        },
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
    owner
        .with_owner_term_ref(commit.exported_root, |tuple| {
            for (index, expected) in expected.into_iter().enumerate() {
                tuple
                    .with_tuple_element(index, |field| {
                        let DecodedExecutionWord::External(reference) =
                            field.word.decode().unwrap()
                        else {
                            panic!("a selected float must use its resident descriptor");
                        };
                        let descriptor = owner
                            .descriptor_reference(NonZeroU32::new(reference.owner_slot()).unwrap())
                            .unwrap();
                        let ResidentDescriptorView::Float(float) =
                            owner.project_descriptor(descriptor).unwrap()
                        else {
                            panic!("a selected float must retain the float family");
                        };
                        assert_eq!(float.bits, expected.to_bits());
                    })
                    .unwrap()
                    .unwrap();
            }
        })
        .unwrap();

    for nonfinite in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let rejection = match PreparedTermBuildPlan::build(0, |builder, _roots| {
            let value = builder.float(nonfinite)?;
            builder.select_result(value)
        }) {
            Ok(_) => panic!("a nonfinite BEAM float must reject before publication"),
            Err(rejection) => rejection,
        };
        assert_eq!(rejection, RegionSetTermBuildRejection::Capacity);
    }
    owner.close();
}

#[test]
fn bounded_structural_len_matches_legacy_dynamic_cost_shapes() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    assert!(ResidentBinaryLeaseDescriptor::try_active_writable(257).is_ok());
    let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let binary = builder.binary(OwnedBinaryBytes::from_vec(vec![0x5a; 7]))?;
        let tuple_fields = [builder.nil()?; 5];
        let tuple = builder.tuple(&tuple_fields)?;
        let map_key = builder.small(1)?;
        let map_value = builder.small(2)?;
        let map = builder.singleton_map(map_key, map_value)?;
        let nil = builder.nil()?;
        let proper_head_three = builder.small(3)?;
        let proper_tail = builder.cons(proper_head_three, nil)?;
        let proper_head_two = builder.small(2)?;
        let proper_middle = builder.cons(proper_head_two, proper_tail)?;
        let proper_head_one = builder.small(1)?;
        let proper = builder.cons(proper_head_one, proper_middle)?;
        let improper_tail = builder.small(99)?;
        let improper_head_three = builder.small(3)?;
        let improper_last = builder.cons(improper_head_three, improper_tail)?;
        let improper_head_two = builder.small(2)?;
        let improper_middle = builder.cons(improper_head_two, improper_last)?;
        let improper_head_one = builder.small(1)?;
        let improper = builder.cons(improper_head_one, improper_middle)?;
        let partial = builder.bitstring(
            OwnedBitstringBytes::try_from_vec(vec![0xa0], 4)
                .expect("four significant bits form a bitstring"),
        )?;
        let scalar = builder.small(42)?;
        let result =
            builder.tuple(&[binary, tuple, map, proper, improper, partial, scalar, nil])?;
        builder.select_result(result)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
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
        .with_owner_term_ref(root, |outer| {
            assert_eq!(outer.bounded_structural_len(160_000).unwrap(), 8);
            for (index, expected) in [7, 5, 1, 3, 3, 1, 1, 1].into_iter().enumerate() {
                outer
                    .with_tuple_element(index, |value| {
                        assert_eq!(value.bounded_structural_len(160_000).unwrap(), expected);
                    })
                    .unwrap()
                    .unwrap();
            }
            outer
                .with_tuple_element(0, |binary| {
                    assert_eq!(binary.binary_len().unwrap(), Some(7));
                    let mut window = [0xa5; 3];
                    assert!(binary.copy_binary_window(2, &mut window).unwrap());
                    assert_eq!(window, [0x5a; 3]);

                    let mut rejected = [0xa5; 3];
                    assert!(!binary.copy_binary_window(6, &mut rejected).unwrap());
                    assert_eq!(rejected, [0xa5; 3]);
                })
                .unwrap()
                .unwrap();
            for index in [5, 6] {
                outer
                    .with_tuple_element(index, |not_binary| {
                        assert_eq!(not_binary.binary_len().unwrap(), None);
                        let mut rejected = [0xa5; 1];
                        assert!(!not_binary.copy_binary_window(0, &mut rejected).unwrap());
                        assert_eq!(rejected, [0xa5; 1]);
                    })
                    .unwrap()
                    .unwrap();
            }
            for index in [3, 4] {
                outer
                    .with_tuple_element(index, |value| {
                        assert_eq!(value.bounded_structural_len(2).unwrap(), 2);
                        assert_eq!(value.bounded_structural_len(0).unwrap(), 0);
                    })
                    .unwrap()
                    .unwrap();
            }
        })
        .unwrap();
    owner.close();

    let store = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domain.vm.clone(),
            vec![
                (persistent_small(1), persistent_small(10)),
                (persistent_small(2), persistent_small(20)),
                (persistent_small(3), persistent_small(30)),
            ],
        )
        .unwrap(),
    );
    let hamt_owner = RegionSetOwner::build(&domain.lease, hamt_only_input(&store, 1, 1)).unwrap();
    hamt_owner
        .with_owner_term_ref(external_word(1), |map| {
            assert_eq!(map.bounded_structural_len(160_000).unwrap(), 3);
        })
        .unwrap();
    hamt_owner.close();
}

#[test]
fn scoped_binary_projection_preserves_leased_windows_and_inline_bounds() {
    let domain = Domain::new();
    let payload: Arc<[u8]> = Arc::from((0_u8..67).collect::<Vec<_>>());
    let inline_one = [0xa5_u8];
    let inline_many = (0_u8..64).collect::<Vec<_>>();
    let inline_many_words = inline_many
        .chunks_exact(8)
        .map(|chunk| u64::from_be_bytes(chunk.try_into().unwrap()))
        .collect::<Vec<_>>();
    let mut young = FreshDirectInput::empty();
    let leased_index = append_direct_object(
        &mut young,
        leased_binary_words(
            ObjectKind::Binary,
            8,
            520,
            1,
            DescriptorSlotGeneration::INITIAL,
        ),
    );
    let unaligned_index = append_direct_object(
        &mut young,
        leased_binary_words(
            ObjectKind::Binary,
            1,
            520,
            1,
            DescriptorSlotGeneration::INITIAL,
        ),
    );
    let empty_index =
        append_direct_object(&mut young, inline_binary_words(ObjectKind::Binary, 0, &[]));
    let one_index = append_direct_object(
        &mut young,
        inline_binary_words(
            ObjectKind::Binary,
            8,
            &[u64::from_be_bytes([inline_one[0], 0, 0, 0, 0, 0, 0, 0])],
        ),
    );
    let many_index = append_direct_object(
        &mut young,
        inline_binary_words(ObjectKind::Binary, 512, &inline_many_words),
    );
    let partial_index = append_direct_object(
        &mut young,
        inline_binary_words(ObjectKind::BitBinary, 9, &[0xff80_0000_0000_0000]),
    );
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young,
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(binary_lease(
                    BinaryLeaseGeneration::Young,
                    Arc::clone(&payload),
                )),
                Some(ResidentDescriptorInput::MatchContext(
                    ResidentMatchContextDescriptor::new(nil_word(), 3, 519).unwrap(),
                )),
                Some(ResidentDescriptorInput::MatchContext(
                    ResidentMatchContextDescriptor::new(nil_word(), 8, 520).unwrap(),
                )),
            ]
            .into_boxed_slice(),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 3,
        },
    )
    .unwrap();
    let root = |index| {
        owner
            .direct_execution_word_for_test(DirectSpace::Young, index, DirectKind::Boxed)
            .unwrap()
    };
    let leased = root(leased_index);
    let unaligned = root(unaligned_index);
    let empty = root(empty_index);
    let one = root(one_index);
    let many = root(many_index);
    let partial = root(partial_index);
    let match_context = external_word(2);
    let aligned_match_context = external_word(3);
    owner
        .overwrite_descriptor_child_for_test(NonZeroU32::new(2).unwrap(), 0, leased)
        .unwrap();
    owner
        .overwrite_descriptor_child_for_test(NonZeroU32::new(3).unwrap(), 0, leased)
        .unwrap();
    let callbacks = Cell::new(0_usize);

    for (word, expected) in [
        (leased, 67),
        (unaligned, 67),
        (empty, 0),
        (one, 1),
        (many, 64),
        (partial, 1),
        (match_context, 67),
    ] {
        owner
            .with_owner_term_ref(word, |bitstring| {
                assert_eq!(
                    bitstring.bitstring_referenced_byte_size().unwrap(),
                    Some(expected)
                );
            })
            .unwrap();
    }

    for (word, expected) in [(leased, 520), (partial, 9), (match_context, 516)] {
        owner
            .with_owner_term_ref(word, |bitstring| {
                assert_eq!(bitstring.bitstring_bit_len().unwrap(), Some(expected));
            })
            .unwrap();
    }

    owner
        .with_owner_term_ref(leased, |binary| {
            let observed = binary
                .with_binary_bytes(|bytes| {
                    callbacks.set(callbacks.get() + 1);
                    assert_eq!(bytes, &payload[1..66]);
                    assert_eq!(bytes.as_ptr(), payload[1..66].as_ptr());
                    bytes.len()
                })
                .unwrap();
            assert_eq!(observed, Some(65));
            let window = binary
                .with_binary_window(2, 5, |bytes| {
                    callbacks.set(callbacks.get() + 1);
                    assert_eq!(bytes, &payload[3..8]);
                    assert_eq!(bytes.as_ptr(), payload[3..8].as_ptr());
                })
                .unwrap();
            assert_eq!(window, Some(()));
            let zero = binary
                .with_binary_window(65, 0, |bytes| {
                    callbacks.set(callbacks.get() + 1);
                    assert!(bytes.is_empty());
                })
                .unwrap();
            assert_eq!(zero, Some(()));
            assert_eq!(
                binary.as_binary_bytes().unwrap(),
                Some(payload[1..66].to_vec())
            );

            let before = callbacks.get();
            assert_eq!(
                binary
                    .with_binary_window(64, 2, |_| callbacks.set(callbacks.get() + 1))
                    .unwrap(),
                None
            );
            assert_eq!(
                binary
                    .with_binary_window(usize::MAX, 1, |_| callbacks.set(callbacks.get() + 1))
                    .unwrap(),
                None
            );
            assert_eq!(callbacks.get(), before);

            let mut copied = [0_u8; 5];
            assert!(binary.copy_binary_window(2, &mut copied).unwrap());
            assert_eq!(copied, payload[3..8]);
            let mut unchanged = [0xa5_u8; 2];
            assert!(!binary.copy_binary_window(64, &mut unchanged).unwrap());
            assert_eq!(unchanged, [0xa5; 2]);
        })
        .unwrap();

    owner
        .with_owner_term_ref(unaligned, |binary| {
            let bytes = binary.copy_aligned_bitstring_bytes().unwrap().unwrap();
            assert_eq!(bytes.len(), 65);
            assert_eq!(&bytes[..3], &[0, 2, 4]);
            assert_eq!(
                binary
                    .with_binary_window(1, 2, |bytes| bytes.to_vec())
                    .unwrap(),
                Some(vec![2, 4])
            );
        })
        .unwrap();

    owner
        .with_owner_term_ref(aligned_match_context, |binary| {
            assert_eq!(binary.bitstring_bit_len().unwrap(), Some(512));
            assert_eq!(
                binary.as_binary_bytes().unwrap(),
                Some(payload[2..66].to_vec())
            );
            assert_eq!(
                binary
                    .with_binary_window(1, 2, |bytes| bytes.to_vec())
                    .unwrap(),
                Some(payload[3..5].to_vec())
            );
        })
        .unwrap();

    // Both actual normalization paths refuse before the visitor. The source
    // word, descriptor cursor and complete bytes remain readable after refusal.
    for (word, expected) in [
        (unaligned, vec![2, 4]),
        (aligned_match_context, payload[3..5].to_vec()),
    ] {
        owner
            .with_owner_term_ref(word, |binary| {
                let source = binary.prepare_binary_match_source().unwrap().unwrap();
                let before = (source.bit_position(), source.bit_end());
                let bytes_before = binary.copy_aligned_bitstring_bytes().unwrap().unwrap();
                let callbacks = Cell::new(0_usize);
                let (rejected, hits) =
                    crate::with_binary_window_normalization_allocation_failure(|| {
                        binary.with_binary_window(1, 2, |_| callbacks.set(callbacks.get() + 1))
                    });
                assert!(matches!(
                    rejected,
                    Err(RegionSetTermProjectionRejection::Allocation)
                ));
                assert_eq!((hits, callbacks.get()), (1, 0));
                let source = binary.prepare_binary_match_source().unwrap().unwrap();
                assert_eq!((source.bit_position(), source.bit_end()), before);
                assert_eq!(
                    binary.copy_aligned_bitstring_bytes().unwrap().unwrap(),
                    bytes_before
                );
                assert_eq!(
                    binary
                        .with_binary_window(1, 2, |bytes| {
                            callbacks.set(callbacks.get() + 1);
                            bytes.to_vec()
                        })
                        .unwrap(),
                    Some(expected)
                );
                assert_eq!(callbacks.get(), 1);
            })
            .unwrap();
    }

    for (word, expected) in [
        (empty, Vec::new()),
        (one, inline_one.to_vec()),
        (many, inline_many.clone()),
    ] {
        owner
            .with_owner_term_ref(word, |binary| {
                assert_eq!(
                    binary
                        .with_binary_bytes(|bytes| {
                            callbacks.set(callbacks.get() + 1);
                            bytes.to_vec()
                        })
                        .unwrap(),
                    Some(expected.clone())
                );
                assert_eq!(binary.as_binary_bytes().unwrap(), Some(expected));
            })
            .unwrap();
    }

    for word in [partial, nil_word(), external_word(2)] {
        owner
            .with_owner_term_ref(word, |not_binary| {
                let before = callbacks.get();
                assert_eq!(
                    not_binary
                        .with_binary_bytes(|_| callbacks.set(callbacks.get() + 1))
                        .unwrap(),
                    None
                );
                assert_eq!(callbacks.get(), before);
            })
            .unwrap();
    }

    owner
        .with_owner_term_ref_pair(leased, many, |leased, inline| {
            let paired = leased
                .with_binary_window(0, 64, |leased_bytes| {
                    inline.with_binary_window(0, 64, |inline_bytes| {
                        callbacks.set(callbacks.get() + 1);
                        assert_eq!(leased_bytes, &payload[1..65]);
                        assert_eq!(leased_bytes.as_ptr(), payload[1..65].as_ptr());
                        assert_eq!(inline_bytes, inline_many);
                    })
                })
                .unwrap()
                .expect("leased window");
            assert_eq!(paired.unwrap(), Some(()));
        })
        .unwrap();
    owner
        .with_owner_term_ref_pair(leased, leased, |left, right| {
            let same_root = left
                .with_binary_window(1, 4, |left_bytes| {
                    right.with_binary_window(2, 4, |right_bytes| {
                        assert_eq!(left_bytes, &payload[2..6]);
                        assert_eq!(right_bytes, &payload[3..7]);
                    })
                })
                .unwrap()
                .expect("left same-root window");
            assert_eq!(same_root.unwrap(), Some(()));
        })
        .unwrap();

    owner
        .overwrite_direct_execution_for_test(
            DirectSpace::Young,
            leased_index + 1,
            ExecutionWord::small(7).unwrap(),
        )
        .unwrap();
    let malformed = RegionSetTermRef {
        owner: &owner,
        word: leased,
        source: None,
        _thread_bound: PhantomData,
    };
    let before = callbacks.get();
    assert!(matches!(
        malformed.with_binary_bytes(|_| callbacks.set(callbacks.get() + 1)),
        Err(RegionSetTermProjectionRejection::OwnerStorageMalformed)
    ));
    assert_eq!(callbacks.get(), before);
    let mut unchanged = [0xa5_u8; 3];
    assert!(matches!(
        malformed.copy_binary_window(0, &mut unchanged),
        Err(RegionSetTermProjectionRejection::OwnerStorageMalformed)
    ));
    assert_eq!(unchanged, [0xa5; 3]);
    owner
        .with_owner_term_ref(match_context, |malformed_context| {
            assert!(matches!(
                malformed_context.bitstring_bit_len(),
                Err(RegionSetTermProjectionRejection::OwnerStorageMalformed)
            ));
        })
        .unwrap();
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
    // An ordered map result uses the same qualified pin and vacant typed
    // record tail, preserving both retained roots and duplicate values.
    let descriptor = LiveB5Source::open(&owner).unwrap().descriptor;
    let grown = owner
        .grow_stopped_inner(
            Some(&domain.lease),
            Box::new([retained, appended.exported_root]),
            B5Growth {
                young_capacity: descriptor.young_capacity,
                old_capacity: descriptor.old_capacity,
                cold_capacity: descriptor.cold_capacity + 1,
            },
            RelocationFaultSelector::default(),
        )
        .unwrap_or_else(|failure| panic!("map reserve: {:?}", failure.rejection));
    owner = grown.owner;
    let retained = grown.roots[0];
    let tuple = grown.roots[1];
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
    // Fail the new descriptor's exact child box, before the audited writer.
    arm_exact_box_overcapacity_fault();
    let (plan, rejection) =
        match owner.try_install_prepared_term_tail_build(&domain.lease, &local, plan, base) {
            Err(failure) => failure,
            Ok(_) => panic!("map child scratch must refuse before publication"),
        };
    assert!(matches!(rejection, RegionSetTermBuildRejection::Allocation));
    assert_eq!(owner_projection_state(&owner), before);
    let map = match owner
        .try_install_prepared_term_tail_build(&domain.lease, &local, plan, base)
        .unwrap_or_else(|(_, rejection)| panic!("map append: {rejection:?}"))
    {
        Ok(commit) => commit,
        Err(_) => panic!("the reserved map record tail must fit"),
    };
    assert!(map.rewritten_existing_roots.is_none());
    assert_eq!(owner.owner_identity().unwrap(), before_identity);
    assert_eq!(map.replacement_young_binary_words, 41);
    assert_eq!(map.replacement_old_binary_words, 43);
    let after = owner_projection_state(&owner);
    assert_eq!(after.base_address, before.base_address);
    assert_eq!(after.requested_bytes, before.requested_bytes);
    assert_eq!(after.direct_words, before.direct_words);
    assert_eq!(after.descriptor.cold_len, before.descriptor.cold_len + 1);
    assert_eq!(
        &after.descriptors[..before.descriptors.len()],
        before.descriptors.as_ref()
    );
    assert!(
        matches!(after.descriptors.last(), Some(DescriptorProjectionState::FlatMap {
            pair_count: 2, order: FlatMapPhysicalOrder::CanonicalAtBuild, children, ..
        }) if children.as_ref() == [ExecutionWord::small(1).unwrap(), retained,
                                   ExecutionWord::small(2).unwrap(), retained])
    );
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

#[test]
fn term_build_recipe_transfer_preserves_storage_and_qualified_root_roles() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let root = external_word(1);
    let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
        let retained = builder.existing(roots.get(0).unwrap())?;
        let small = builder.small(7)?;
        let tuple = builder.tuple(&[retained, retained, small])?;
        builder.select_result(tuple)
    })
    .unwrap();
    let values = plan.values.as_ptr() as usize;
    let nodes = plan.nodes.as_ptr() as usize;
    let transfer = plan.into_transfer();
    let transfer = std::thread::spawn(move || {
        let plan = transfer.restore();
        assert_eq!(plan.values.as_ptr() as usize, values);
        assert_eq!(plan.nodes.as_ptr() as usize, nodes);
        plan.into_transfer()
    })
    .join()
    .unwrap();
    let prepared = transfer
        .restore()
        .prepare_same_vm_process_term_build(
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([0])).unwrap(),
        )
        .unwrap();
    let commit = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([root]),
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 0,
                old_binary_words: 0,
            },
            prepared,
        )
        .unwrap();
    owner
        .with_owner_term_ref(commit.exported_root, |tuple| {
            tuple
                .with_tuple_element(0, |left| {
                    tuple
                        .with_tuple_element(1, |right| {
                            assert!(left.exact_equal(&right).unwrap());
                        })
                        .unwrap()
                        .unwrap();
                })
                .unwrap()
                .unwrap();
            tuple
                .with_tuple_element(2, |small| assert_eq!(small.as_small(), Some(7)))
                .unwrap()
                .unwrap();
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

#[test]
fn semantic_workspace_transfer_preserves_selection_and_foreign_refusal() {
    let domain = Domain::new();
    let owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let sibling = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let operation_qualification = Arc::new(());
    let mut operation_only = PreparedLexicalSemanticWorkspace::new();
    operation_only.operation = Some(PreparedLexicalSemanticOperation {
        identity: owner.root_scan_identity(&domain.lease).unwrap(),
        qualification: PreparedLexicalSemanticQualification::Activated(Arc::clone(
            &operation_qualification,
        )),
        purpose: PreparedLexicalSemanticPurpose::ExactHash,
    });
    operation_only.hash_returned = Some(991);
    let (rejection, operation_only) =
        match withdraw_semantic_workspace(operation_only, &sibling, &domain.lease) {
            Err(failure) => failure,
            Ok(_) => panic!("operation publication must qualify without a selection"),
        };
    assert!(matches!(
        rejection,
        RegionSetSemanticWorkspaceTransferRejection::Root(
            RegionRootValidationRejection::OwnerGenerationMismatch { .. }
        )
    ));
    assert_eq!(operation_only.hash_returned, Some(991));
    let operation_transfer = withdraw_semantic_workspace(operation_only, &owner, &domain.lease)
        .unwrap_or_else(|(rejection, _)| panic!("operation transfer retry: {rejection:?}"));
    let (rejection, operation_transfer) =
        match rejoin_semantic_workspace(operation_transfer, &sibling, &domain.lease) {
            Err(failure) => failure,
            Ok(_) => panic!("operation publication must rejoin its original heap"),
        };
    assert!(matches!(
        rejection,
        RegionSetSemanticWorkspaceTransferRejection::Root(
            RegionRootValidationRejection::OwnerGenerationMismatch { .. }
        )
    ));
    let operation_only = rejoin_semantic_workspace(operation_transfer, &owner, &domain.lease)
        .unwrap_or_else(|(rejection, _)| panic!("operation restore retry: {rejection:?}"));
    assert_eq!(operation_only.hash_returned, Some(991));
    assert!(operation_only.get_map_elements.is_none());
    let PreparedLexicalSemanticQualification::Activated(actual_qualification) =
        &operation_only.operation.as_ref().unwrap().qualification
    else {
        panic!("the original activated qualification survives owner transfer");
    };
    assert!(Arc::ptr_eq(actual_qualification, &operation_qualification));
    drop(operation_only);
    let word = external_word(1);
    let pin = owner
        .with_owner_term_ref(word, |value| value.pin().unwrap())
        .unwrap();
    let qualification = Arc::new(());
    let mut workspace = PreparedLexicalSemanticWorkspace::new();
    workspace.instruction_barrier = Some((19, PreparedLexicalSemanticPurpose::GetMapElements));
    workspace.hash_returned = Some(71);
    workspace.get_map_elements = Some(PreparedGetMapElementsSelectionState {
        expected: 2,
        identity: Some(owner.root_scan_identity(&domain.lease).unwrap()),
        qualification: Some(Arc::clone(&qualification)),
        matches: Vec::new(),
        values: vec![PreparedGetMapElementsValueSelection::Resident(pin)],
    });
    let forward = workspace
        .prepare_owner_transfer_storage(&owner, &domain.lease)
        .unwrap();
    let inverse = workspace
        .prepare_owner_rollback_storage(&owner, &domain.lease)
        .unwrap();
    let inverse_values = inverse.0.as_ptr();
    let transfer = workspace.into_prepared_owner_transfer(forward);
    let (rejection, transfer) = match rejoin_semantic_workspace(transfer, &sibling, &domain.lease) {
        Err(failure) => failure,
        Ok(_) => panic!("foreign owner cannot restore semantic custody"),
    };
    assert!(matches!(
        rejection,
        RegionSetSemanticWorkspaceTransferRejection::Root(
            RegionRootValidationRejection::OwnerGenerationMismatch { .. }
        )
    ));
    // Destination refusal leaves source-local inverse storage untouched.
    transfer
        .validate_owner_restore(&owner, &domain.lease)
        .unwrap();
    let workspace = transfer.into_prepared_owner_restore(inverse);
    assert_eq!(
        workspace.get_map_elements.as_ref().unwrap().values.as_ptr(),
        inverse_values
    );
    assert_eq!(workspace.hash_returned, Some(71));
    let transfer = withdraw_semantic_workspace(workspace, &owner, &domain.lease)
        .unwrap_or_else(|(rejection, _)| panic!("semantic transfer after rollback: {rejection:?}"));
    sibling.close();
    let lease = domain.owner.acquire_scheduler_lease().unwrap();
    let owner = std::thread::spawn(move || {
        let workspace = rejoin_semantic_workspace(transfer, &owner, &lease)
            .unwrap_or_else(|(rejection, _)| panic!("semantic restore: {rejection:?}"));
        assert_eq!(
            workspace.instruction_barrier,
            Some((19, PreparedLexicalSemanticPurpose::GetMapElements))
        );
        assert_eq!(workspace.hash_returned, Some(71));
        let selection = workspace.get_map_elements.unwrap();
        assert_eq!(selection.expected, 2);
        assert!(Arc::ptr_eq(
            selection.qualification.as_ref().unwrap(),
            &qualification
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
        drop(selection);
        owner
    })
    .join()
    .unwrap();
    owner.close();
}

fn custody_selection(
    owner: &RegionSetOwner,
    lease: &SchedulerTermLease,
    word: ExecutionWord,
    qualification: &Arc<()>,
) -> PreparedGetMapElementsSelectionState {
    let pin = owner
        .with_owner_term_ref(word, |value| value.pin().unwrap())
        .unwrap();
    PreparedGetMapElementsSelectionState {
        expected: 2,
        identity: Some(owner.root_scan_identity(lease).unwrap()),
        qualification: Some(Arc::clone(qualification)),
        matches: Vec::new(),
        values: vec![PreparedGetMapElementsValueSelection::Resident(pin)],
    }
}

fn custody_hybrid_schedule(parent_role: usize) -> PreparedMapUpdateHybridSchedule {
    PreparedMapUpdateHybridSchedule {
        parent_role,
        requester: PreparedMapUpdateSemanticTaskTarget::Main,
        version: PreparedMapUpdateHybridVersion {
            store: Weak::new(),
            plan: Weak::new(),
            overlay: PreparedMapUpdateHybridOverlayVersion::Detached,
            base_len: 0,
            overlay_len: 0,
            logical_len: 0,
        },
        entries: Vec::new(),
        state: PreparedMapUpdateHybridScheduleState::ReadyOrdered,
        mode: PreparedMapUpdateHybridScheduleMode::Ordered,
        bindings: PersistentSemanticPlanBindingSession::new(),
        order_semantic: PreparedLexicalSemanticWorkspace::new(),
    }
}

/// A candidate workspace whose main and Hybrid-order lexical workspaces each
/// hold one resident pin.
fn custody_candidate_workspace(
    owner: &RegionSetOwner,
    lease: &SchedulerTermLease,
    word: ExecutionWord,
    qualification: &Arc<()>,
    hybrid_schedules: usize,
) -> PreparedMapUpdateCandidateSemanticWorkspace {
    let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
    workspace.receipt_update_generation = Some(3);
    workspace.candidate = Some(7);
    workspace.resident_publication = Some(owner.root_scan_identity(lease).unwrap());
    workspace.semantic.hash_returned = Some(71);
    workspace.semantic.get_map_elements =
        Some(custody_selection(owner, lease, word, qualification));
    for index in 0..hybrid_schedules {
        let mut schedule = custody_hybrid_schedule(11 + index);
        schedule.order_semantic.hash_returned = Some(72 + index as u64);
        schedule.order_semantic.get_map_elements =
            Some(custody_selection(owner, lease, word, qualification));
        workspace.hybrid_schedules.push(schedule);
        workspace.hybrid_schedule_indices.insert(11 + index, index);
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
    qualification: &Arc<()>,
) {
    assert_eq!(workspace.receipt_update_generation, Some(3));
    assert_eq!(workspace.candidate, Some(7));
    assert_eq!(workspace.semantic.hash_returned, Some(71));
    assert_eq!(workspace.hybrid_schedules.len(), 1);
    assert_eq!(workspace.hybrid_schedules[0].parent_role, 11);
    assert_eq!(workspace.hybrid_schedule_indices.get(&11), Some(&0));
    assert_eq!(
        workspace.hybrid_schedules[0].order_semantic.hash_returned,
        Some(72)
    );
    for selection in [
        workspace.semantic.get_map_elements.as_ref().unwrap(),
        workspace.hybrid_schedules[0]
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

#[test]
fn candidate_workspace_custody_refuses_foreign_owner_and_round_trips_across_threads() {
    let domain = Domain::new();
    let owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let sibling = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let word = external_word(1);
    let qualification = Arc::new(());
    let workspace = custody_candidate_workspace(&owner, &domain.lease, word, &qualification, 1);

    assert_foreign_owner_refusal(workspace.prepare_owner_transfer_storage(&sibling, &domain.lease));
    assert_foreign_owner_refusal(workspace.prepare_owner_rollback_storage(&sibling, &domain.lease));
    assert_eq!(
        workspace.candidate,
        Some(7),
        "refusal leaves the source intact"
    );

    let forward = workspace
        .prepare_owner_transfer_storage(&owner, &domain.lease)
        .unwrap();
    let inverse = workspace
        .prepare_owner_rollback_storage(&owner, &domain.lease)
        .unwrap();
    let inverse_buffers = candidate_storage_buffers(&inverse);
    let transfer = workspace.into_prepared_owner_transfer(forward);
    assert_foreign_owner_refusal(transfer.prepare_owner_restore_storage(&sibling, &domain.lease));
    transfer
        .validate_owner_restore(&owner, &domain.lease)
        .unwrap();
    let restored = transfer.into_prepared_owner_restore(inverse);
    assert_eq!(
        candidate_workspace_buffers(&restored),
        inverse_buffers,
        "rollback reuses the preadmitted inverse buffers"
    );
    assert_restored_candidate_workspace(&restored, &owner, word, &qualification);

    let forward = restored
        .prepare_owner_transfer_storage(&owner, &domain.lease)
        .unwrap();
    let transfer = restored.into_prepared_owner_transfer(forward);
    sibling.close();
    let lease = domain.owner.acquire_scheduler_lease().unwrap();
    let owner = std::thread::spawn(move || {
        let inverse = transfer
            .prepare_owner_restore_storage(&owner, &lease)
            .unwrap();
        let restored = transfer.into_prepared_owner_restore(inverse);
        assert_restored_candidate_workspace(&restored, &owner, word, &qualification);
        drop(restored);
        owner
    })
    .join()
    .unwrap();
    owner.close();
}

#[test]
fn candidate_workspace_custody_storage_must_match_the_converted_source() {
    let domain = Domain::new();
    let owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let word = external_word(1);
    let qualification = Arc::new(());
    let two = custody_candidate_workspace(&owner, &domain.lease, word, &qualification, 2);
    let one = custody_candidate_workspace(&owner, &domain.lease, word, &qualification, 1);
    let storage_for_two = two
        .prepare_owner_transfer_storage(&owner, &domain.lease)
        .unwrap();
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        drop(one.into_prepared_owner_transfer(storage_for_two));
    }));
    assert!(
        panicked.is_err(),
        "storage sized for another source must be refused"
    );
    drop(two);
    owner.close();
}

fn custody_batch(
    owner: &RegionSetOwner,
    lease: &SchedulerTermLease,
    word: ExecutionWord,
    qualification: &Arc<()>,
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
    qualification: &Arc<()>,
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

#[test]
fn selection_batch_custody_refuses_foreign_owner_and_round_trips_across_threads() {
    let domain = Domain::new();
    let owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let sibling = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let word = external_word(1);
    let qualification = Arc::new(());
    let batch = custody_batch(&owner, &domain.lease, word, &qualification, 1);

    assert_foreign_owner_refusal(batch.prepare_owner_transfer_storage(&sibling, &domain.lease));
    assert_foreign_owner_refusal(batch.prepare_owner_rollback_storage(&sibling, &domain.lease));
    assert_eq!(batch.values.len(), 2, "refusal leaves the source intact");

    let forward = batch
        .prepare_owner_transfer_storage(&owner, &domain.lease)
        .unwrap();
    let inverse = batch
        .prepare_owner_rollback_storage(&owner, &domain.lease)
        .unwrap();
    let inverse_values = inverse.0.as_ptr();
    let transfer = batch.into_prepared_owner_transfer(forward);
    assert_foreign_owner_refusal(transfer.prepare_owner_restore_storage(&sibling, &domain.lease));
    transfer
        .validate_owner_restore(&owner, &domain.lease)
        .unwrap();
    let restored = transfer.into_prepared_owner_restore(inverse);
    assert_eq!(
        restored.values.as_ptr(),
        inverse_values,
        "rollback reuses the preadmitted inverse buffer"
    );
    assert_restored_batch(&restored, &owner, word, &qualification);

    let forward = restored
        .prepare_owner_transfer_storage(&owner, &domain.lease)
        .unwrap();
    let transfer = restored.into_prepared_owner_transfer(forward);
    sibling.close();
    let lease = domain.owner.acquire_scheduler_lease().unwrap();
    let owner = std::thread::spawn(move || {
        let inverse = transfer
            .prepare_owner_restore_storage(&owner, &lease)
            .unwrap();
        let restored = transfer.into_prepared_owner_restore(inverse);
        assert_restored_batch(&restored, &owner, word, &qualification);
        drop(restored);
        owner
    })
    .join()
    .unwrap();
    owner.close();
}

#[test]
fn selection_batch_custody_storage_must_hold_the_converted_source() {
    let domain = Domain::new();
    let owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let word = external_word(1);
    let qualification = Arc::new(());
    let small = custody_batch(&owner, &domain.lease, word, &qualification, 0);
    let large = custody_batch(&owner, &domain.lease, word, &qualification, 1);
    let storage_for_small = small
        .prepare_owner_transfer_storage(&owner, &domain.lease)
        .unwrap();
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        drop(large.into_prepared_owner_transfer(storage_for_small));
    }));
    assert!(
        panicked.is_err(),
        "storage too small for the source must be refused"
    );
    drop(small);
    owner.close();
}

fn hybrid_detach_fixture(domain: &Domain) -> (RegionSetOwner, ExecutionWord) {
    let base = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domain.vm.clone(),
            vec![(persistent_small(2), persistent_small(20))],
        )
        .unwrap(),
    );
    let overlay_hash = base.map_update_hash_for_test(&persistent_small(1)).unwrap();
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![Some(ResidentDescriptorInput::MapOrigin(
                ResidentMapOriginDescriptor::new([
                    ExecutionWord::small(1).unwrap(),
                    ExecutionWord::small(99).unwrap(),
                ]),
            ))]
            .into_boxed_slice(),
            hamt_descriptors: vec![hybrid_hamt_descriptor_for_store_origin_hash(
                base,
                1,
                1,
                overlay_hash,
            )]
            .into_boxed_slice(),
            descriptor_capacity: 2,
        },
    )
    .unwrap();
    (owner, external_word(2))
}

/// Advance a detach session one bounded step; false once it is Ready.
fn step_fragment_detach_session_for_test(
    owner: &mut RegionSetOwner,
    lease: &SchedulerTermLease,
    session: &mut RegionSetFragmentDetachSession,
) -> bool {
    match owner
        .advance_fragment_root_batch_detach(lease, session)
        .unwrap()
    {
        RegionSetFragmentDetachProgress::Pending { .. } => {}
        RegionSetFragmentDetachProgress::NeedCapacity { need, .. } => owner
            .try_reserve_fragment_root_batch_detach_capacity(session, need)
            .unwrap(),
        RegionSetFragmentDetachProgress::NeedResidentSemanticRoot {
            need,
            placeholder_prepared: false,
            ..
        } => owner
            .prepare_fragment_root_batch_detach_semantic_root(session, &need)
            .unwrap(),
        RegionSetFragmentDetachProgress::NeedResidentSemanticRoot {
            need,
            placeholder_prepared: true,
            ..
        } => owner
            .fulfill_fragment_root_batch_detach_semantic_root(lease, session, &need)
            .unwrap(),
        RegionSetFragmentDetachProgress::Ready { .. } => return false,
        RegionSetFragmentDetachProgress::NeedEntryAllocation { .. } => {
            panic!("the fixture never exhausts entry allocation")
        }
    }
    true
}

fn start_midway_detach_session(
    owner: &mut RegionSetOwner,
    lease: &SchedulerTermLease,
    root: ExecutionWord,
) -> RegionSetFragmentDetachSession {
    let mut session = owner
        .start_fragment_root_batch_detach(lease, vec![root])
        .unwrap();
    for _ in 0..16_384 {
        if let Some(current) = session.hybrid.current.as_mut() {
            // Give the suspended candidate workspace a resident pin to carry.
            current.workspace.semantic.get_map_elements =
                Some(custody_selection(owner, lease, root, &Arc::new(())));
            return session;
        }
        assert!(step_fragment_detach_session_for_test(
            owner,
            lease,
            &mut session
        ));
    }
    panic!("the fixture never reached a Hybrid map in progress");
}

fn detach_progress_marker(session: &RegionSetFragmentDetachSession) -> (usize, usize, usize) {
    let current = session.hybrid.current.as_ref().unwrap();
    (
        session.hybrid.cursor,
        current.hybrid_ordinal,
        current.position,
    )
}

#[test]
fn detach_session_custody_refuses_foreign_owner_and_resumes_across_threads() {
    let domain = Domain::new();
    let (mut owner, root) = hybrid_detach_fixture(&domain);
    let sibling = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let session = start_midway_detach_session(&mut owner, &domain.lease, root);
    let marker = detach_progress_marker(&session);

    assert_foreign_owner_refusal(session.prepare_owner_transfer_storage(&sibling, &domain.lease));
    assert_foreign_owner_refusal(session.prepare_owner_rollback_storage(&sibling, &domain.lease));
    assert_eq!(detach_progress_marker(&session), marker);

    let forward = session
        .prepare_owner_transfer_storage(&owner, &domain.lease)
        .unwrap();
    let inverse = session
        .prepare_owner_rollback_storage(&owner, &domain.lease)
        .unwrap();
    let inverse_buffers = detach_storage_buffers(&inverse);
    let transfer = session.into_prepared_owner_transfer(forward);
    assert_foreign_owner_refusal(transfer.prepare_owner_restore_storage(&sibling, &domain.lease));
    assert_foreign_owner_refusal(
        transfer
            .validate_owner_restore(&sibling, &domain.lease)
            .map(|()| 0),
    );
    transfer
        .validate_owner_restore(&owner, &domain.lease)
        .unwrap();
    let session = transfer.into_prepared_owner_restore(inverse);
    assert_eq!(detach_progress_marker(&session), marker);
    assert_eq!(
        detach_session_buffers(&session),
        inverse_buffers,
        "rollback reuses the preadmitted inverse buffers"
    );

    let forward = session
        .prepare_owner_transfer_storage(&owner, &domain.lease)
        .unwrap();
    let transfer = session.into_prepared_owner_transfer(forward);
    sibling.close();
    let lease = domain.owner.acquire_scheduler_lease().unwrap();
    let (owner, detached) = std::thread::spawn(move || {
        let inverse = transfer
            .prepare_owner_restore_storage(&owner, &lease)
            .unwrap();
        let mut session = transfer.into_prepared_owner_restore(inverse);
        assert_eq!(detach_progress_marker(&session), marker);
        finish_fragment_detach_session_for_test(&mut owner, &lease, &mut session);
        let detached = owner
            .finish_fragment_root_batch_detach(&lease, session)
            .unwrap();
        (owner, detached)
    })
    .join()
    .unwrap();
    assert_eq!(
        detached.report.exported_roots, 1,
        "only the final map root is published"
    );
    drop(detached);
    owner.close();
}

#[test]
fn detach_session_custody_storage_must_match_the_converted_source() {
    let domain = Domain::new();
    let (mut owner, root) = hybrid_detach_fixture(&domain);
    let midway = start_midway_detach_session(&mut owner, &domain.lease, root);
    let fresh = owner
        .start_fragment_root_batch_detach(&domain.lease, vec![root])
        .unwrap();
    assert!(fresh.hybrid.current.is_none());
    let storage_for_midway = midway
        .prepare_owner_transfer_storage(&owner, &domain.lease)
        .unwrap();
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        drop(fresh.into_prepared_owner_transfer(storage_for_midway));
    }));
    assert!(
        panicked.is_err(),
        "populated storage cannot convert an empty session"
    );
    owner.cancel_fragment_root_batch_detach(midway);
    owner.close();
}

fn portable_hash_fixture(domain: &Domain) -> (RegionSetOwner, ExecutionWord) {
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![Some(ResidentDescriptorInput::MapOrigin(
                ResidentMapOriginDescriptor::new([
                    ExecutionWord::small(8).unwrap(),
                    ExecutionWord::small(80).unwrap(),
                ]),
            ))]
            .into_boxed_slice(),
            hamt_descriptors: vec![hybrid_hamt_descriptor_for_origin(domain, 1, 1)]
                .into_boxed_slice(),
            descriptor_capacity: 2,
        },
    )
    .unwrap();
    (owner, external_word(2))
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
    session.maps[0].workspace.semantic.get_map_elements =
        Some(custody_selection(owner, lease, source, &Arc::new(())));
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

#[test]
fn portable_hash_session_custody_refuses_foreign_owner_and_resumes_across_threads() {
    let domain = Domain::new();
    let (owner, source) = portable_hash_fixture(&domain);
    let sibling = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let session = start_midway_portable_hash_session(&owner, &domain.lease, source);
    let marker = portable_hash_progress_marker(&session);

    assert_foreign_owner_refusal(session.prepare_owner_transfer_storage(&sibling, &domain.lease));
    assert_foreign_owner_refusal(session.prepare_owner_rollback_storage(&sibling, &domain.lease));
    assert_eq!(portable_hash_progress_marker(&session), marker);

    let forward = session
        .prepare_owner_transfer_storage(&owner, &domain.lease)
        .unwrap();
    let inverse = session
        .prepare_owner_rollback_storage(&owner, &domain.lease)
        .unwrap();
    let inverse_buffers = portable_hash_storage_buffers(&inverse);
    let transfer = session.into_prepared_owner_transfer(forward);
    assert_foreign_owner_refusal(transfer.prepare_owner_restore_storage(&sibling, &domain.lease));
    assert_foreign_owner_refusal(
        transfer
            .validate_owner_restore(&sibling, &domain.lease)
            .map(|()| 0),
    );
    transfer
        .validate_owner_restore(&owner, &domain.lease)
        .unwrap();
    let session = transfer.into_prepared_owner_restore(inverse);
    assert_eq!(portable_hash_progress_marker(&session), marker);
    assert_eq!(
        portable_hash_session_buffers(&session),
        inverse_buffers,
        "rollback reuses the preadmitted inverse buffers"
    );

    let forward = session
        .prepare_owner_transfer_storage(&owner, &domain.lease)
        .unwrap();
    let transfer = session.into_prepared_owner_transfer(forward);
    sibling.close();
    let lease = domain.owner.acquire_scheduler_lease().unwrap();
    let (owner, actual) = std::thread::spawn(move || {
        let inverse = transfer
            .prepare_owner_restore_storage(&owner, &lease)
            .unwrap();
        let mut session = transfer.into_prepared_owner_restore(inverse);
        assert_eq!(portable_hash_progress_marker(&session), marker);
        let actual = finish_resident_portable_hash_for_test(&owner, &lease, &mut session);
        (owner, actual)
    })
    .join()
    .unwrap();
    let expected = expected_portable_hash(
        PortableHashAlgorithm::Hash2,
        [
            PortableHashEvent::BeginMap { pair_count: 2 },
            PortableHashEvent::Integer(1),
            PortableHashEvent::Integer(10),
            PortableHashEvent::Integer(8),
            PortableHashEvent::Integer(80),
            PortableHashEvent::End,
        ],
    );
    assert_eq!(
        actual, expected,
        "the resumed hash equals an uninterrupted one"
    );
    owner.close();
}

#[test]
fn portable_hash_session_custody_storage_must_match_the_converted_source() {
    let domain = Domain::new();
    let (owner, source) = portable_hash_fixture(&domain);
    let midway = start_midway_portable_hash_session(&owner, &domain.lease, source);
    let fresh = owner
        .start_portable_hash_session(&domain.lease, source, RegionSetPortableHashAlgorithm::Hash2)
        .unwrap();
    let storage_for_midway = midway
        .prepare_owner_transfer_storage(&owner, &domain.lease)
        .unwrap();
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        drop(fresh.into_prepared_owner_transfer(storage_for_midway));
    }));
    assert!(
        panicked.is_err(),
        "storage for one map frame cannot convert zero frames"
    );
    drop(midway);
    owner.close();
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
            .hybrid_semantics
            .iter()
            .map(|values| values.0.as_ptr().cast())
            .collect(),
        storage.hybrid_schedules.as_ptr().cast(),
    )
}

fn candidate_workspace_buffers(
    workspace: &PreparedMapUpdateCandidateSemanticWorkspace,
) -> CandidateBuffers {
    (
        selection_values_pointer(&workspace.semantic),
        workspace
            .hybrid_schedules
            .iter()
            .map(|schedule| selection_values_pointer(&schedule.order_semantic))
            .collect(),
        workspace.hybrid_schedules.as_ptr().cast(),
    )
}

fn detach_storage_buffers(
    storage: &RegionSetFragmentDetachSessionOwnerRestoreStorage,
) -> Option<CandidateBuffers> {
    storage.0.as_ref().map(candidate_storage_buffers)
}

fn detach_session_buffers(session: &RegionSetFragmentDetachSession) -> Option<CandidateBuffers> {
    session
        .hybrid
        .current
        .as_ref()
        .map(|current| candidate_workspace_buffers(&current.workspace))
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

#[test]
fn pinned_term_borrowed_custody_refuses_foreign_owner_and_preserves_source_inverse() {
    let domain = Domain::new();
    let owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let sibling = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let word = external_word(1);
    let pin = owner
        .with_owner_term_ref(word, |value| value.pin().unwrap())
        .unwrap();
    assert!(
        sibling
            .prepare_pinned_term_owner_transfer_storage(&domain.lease, &pin)
            .is_err()
    );
    let (forward, inverse) = owner
        .prepare_pinned_term_owner_transfer_storage(&domain.lease, &pin)
        .unwrap();
    let flight = pin.into_prepared_owner_transfer(forward);
    assert!(
        sibling
            .prepare_pinned_term_owner_restore_storage(&domain.lease, &flight)
            .is_err()
    );
    owner
        .validate_pinned_term_owner_restore(&domain.lease, &flight)
        .unwrap();
    let pin = flight.into_prepared_owner_restore(inverse);
    owner
        .with_owner_pinned_term_ref_pair(&pin, word, |left, right| {
            assert!(left.exact_equal(&right).unwrap())
        })
        .unwrap();
    drop(pin);
    sibling.close();
    owner.close();
}

#[test]
fn pinned_term_owner_transfer_moves_with_the_same_heap() {
    let domain = Domain::new();
    let owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let word = external_word(1);
    let pin = owner
        .with_owner_term_ref(word, |value| value.pin().unwrap())
        .unwrap();
    let transfer = owner
        .prepare_pinned_term_owner_transfer(&domain.lease, pin)
        .unwrap_or_else(|(rejection, _)| panic!("pin transfer: {rejection:?}"));
    let before = owner.owner_identity().unwrap();
    let lease = domain.owner.acquire_scheduler_lease().unwrap();
    let owner = std::thread::spawn(move || {
        let pin = owner
            .restore_pinned_term_owner_transfer(&lease, transfer)
            .unwrap_or_else(|(rejection, _)| panic!("pin restore: {rejection:?}"));
        assert_eq!(owner.owner_identity().unwrap(), before);
        owner
            .with_owner_pinned_term_ref_pair(&pin, word, |left, right| {
                assert!(left.exact_equal(&right).unwrap());
            })
            .unwrap();
        drop(pin);
        owner
    })
    .join()
    .unwrap();
    assert_eq!(owner.owner_identity().unwrap(), before);
    owner.close();
}

#[test]
fn pinned_term_owner_transfer_refuses_other_heaps_and_preserves_sources() {
    let domain = Domain::new();
    let foreign_domain = Domain::new();
    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let sibling = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let pin = owner
        .with_owner_term_ref(nil_word(), |value| value.pin().unwrap())
        .unwrap();
    let (rejection, pin) =
        match owner.prepare_pinned_term_owner_transfer(&foreign_domain.lease, pin) {
            Err(failure) => failure,
            Ok(_) => panic!("a foreign lease cannot detach a pin"),
        };
    assert!(matches!(
        rejection,
        RegionSetPinnedTermTransferRejection::TermDomain(TermDomainClockRejection::DomainMismatch)
    ));
    let transfer = owner
        .prepare_pinned_term_owner_transfer(&domain.lease, pin)
        .unwrap_or_else(|(rejection, _)| panic!("source retry: {rejection:?}"));
    let (rejection, transfer) =
        match sibling.restore_pinned_term_owner_transfer(&domain.lease, transfer) {
            Err(failure) => failure,
            Ok(_) => panic!("an immediate word cannot disguise a different heap"),
        };
    assert!(matches!(
        rejection,
        RegionSetPinnedTermTransferRejection::Pin(RegionSetPinnedTermBatchRejection::Pin {
            rejection: RegionSetPinnedTermRejection::OwnerGenerationMismatch,
            ..
        })
    ));
    let pin = owner
        .restore_pinned_term_owner_transfer(&domain.lease, transfer)
        .unwrap_or_else(|(rejection, _)| panic!("original owner retry: {rejection:?}"));
    owner
        .with_owner_pinned_term_ref_pair(&pin, nil_word(), |left, right| {
            assert!(left.exact_equal(&right).unwrap());
        })
        .unwrap();
    drop(pin);
    sibling.close();
    owner.close();
}

#[test]
fn transaction_local_pins_reject_foreign_and_faulted_scratch_without_mutation() {
    let domain = Domain::new();
    let foreign_domain = Domain::new();
    let owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let foreign = RegionSetOwner::build_empty(&foreign_domain.lease).unwrap();
    let foreign_pin = foreign
        .with_owner_term_ref(ExecutionWord::nil(), |value| value.pin().unwrap())
        .unwrap();
    let identity = owner.root_scan_identity(&domain.lease).unwrap();
    let before = owner_projection_state(&owner);
    assert!(matches!(
        owner
            .combine_complete_roots_and_pins(&identity, 0, core::iter::empty(), vec![foreign_pin],),
        Err(RegionSetPinnedTermBatchRejection::Pin {
            rejection: RegionSetPinnedTermRejection::ForeignDomain,
            ..
        })
    ));
    assert_eq!(owner_projection_state(&owner), before);

    let local_pin = owner
        .with_owner_term_ref(ExecutionWord::nil(), |value| value.pin().unwrap())
        .unwrap();
    arm_exact_box_overcapacity_fault();
    assert!(matches!(
        owner.combine_complete_roots_and_pins(&identity, 0, core::iter::empty(), vec![local_pin],),
        Err(RegionSetPinnedTermBatchRejection::Allocation)
    ));
    assert_eq!(owner_projection_state(&owner), before);
    foreign.close();
    owner.close();
}

#[test]
fn single_transaction_pin_preserves_validation_and_exact_scratch_contract() {
    let domain = Domain::new();
    let foreign_domain = Domain::new();
    let owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let foreign = RegionSetOwner::build_empty(&foreign_domain.lease).unwrap();
    let identity = owner.root_scan_identity(&domain.lease).unwrap();
    let before = owner_projection_state(&owner);
    let foreign_pin = foreign
        .with_owner_term_ref(nil_word(), |value| value.pin().unwrap())
        .unwrap();
    arm_exact_box_overcapacity_fault();
    assert!(matches!(
        owner.combine_complete_roots_and_pin(&identity, 0, core::iter::empty(), foreign_pin),
        Err(RegionSetPinnedTermBatchRejection::Pin {
            rejection: RegionSetPinnedTermRejection::ForeignDomain,
            ..
        })
    ));
    // The foreign refusal must leave the allocation fault armed.
    let pin = owner
        .with_owner_term_ref(nil_word(), |value| value.pin().unwrap())
        .unwrap();
    assert!(matches!(
        owner.combine_complete_roots_and_pin(&identity, 0, core::iter::empty(), pin),
        Err(RegionSetPinnedTermBatchRejection::Allocation)
    ));
    assert_eq!(owner_projection_state(&owner), before);
    let pin = owner
        .with_owner_term_ref(nil_word(), |value| value.pin().unwrap())
        .unwrap();
    assert!(matches!(
        owner.combine_complete_roots_and_pin(&identity, 1, core::iter::empty(), pin),
        Err(
            RegionSetPinnedTermBatchRejection::CompleteRootCountMismatch {
                expected: 1,
                observed: 0
            }
        )
    ));
    let pin = owner
        .with_owner_term_ref(nil_word(), |value| value.pin().unwrap())
        .unwrap();
    let combined = owner
        .combine_complete_roots_and_pin(&identity, 1, [nil_word()].into_iter(), pin)
        .unwrap();
    assert_eq!(&*combined, &[nil_word(), nil_word()]);
    assert_eq!(owner_projection_state(&owner), before);
    foreign.close();
    owner.close();
}

#[test]
fn unused_transaction_pin_does_not_change_binary_vheap_accounting() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let existing = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let pin = owner
        .with_owner_term_ref(existing, |value| value.pin().unwrap())
        .unwrap();
    let identity = owner.root_scan_identity(&domain.lease).unwrap();
    let combined = owner
        .combine_complete_roots_and_pins(&identity, 1, [existing].into_iter(), vec![pin])
        .unwrap();
    let plan = PreparedTermBuildPlan::build(1, |builder, _roots| {
        let result = builder.small(11)?;
        builder.select_result(result)
    })
    .unwrap()
    .prepare_same_vm_process_term_build_with_transient_pins(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        1,
        1,
    )
    .unwrap();
    let commit = owner
        .install_prepared_term_build(
            &domain.lease,
            combined,
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 101,
                old_binary_words: 103,
            },
            plan,
        )
        .unwrap();
    assert!(commit.rewritten_existing_roots.is_none());
    assert_eq!(commit.replacement_young_binary_words, 101);
    assert_eq!(commit.replacement_old_binary_words, 103);
    assert_eq!(
        commit.exported_root.decode().unwrap(),
        DecodedExecutionWord::Small(11)
    );
    owner.close();
}

#[test]
fn transaction_pin_source_exposes_no_word_or_owner_projection() {
    let source = include_str!("../storage.rs");
    let pin_clone = ["impl Clone for RegionSet", "PinnedTerm"].concat();
    let pin = source
        .split("pub struct RegionSetPinnedTerm")
        .nth(1)
        .and_then(|tail| tail.split("}\n").next())
        .expect("the RegionSet pin declaration remains present");
    assert!(!pin.contains("pub word"));
    assert!(!pin.contains("pub owner"));
    assert!(!source.contains(&pin_clone));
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
            let descriptor = unsafe { &*record.cast::<ResidentBinaryLeaseDescriptor>().as_ptr() };
            (descriptor.owner.accessible_bytes().to_vec(), true)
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
            let descriptor = unsafe { &*record.cast::<ResidentBinaryLeaseDescriptor>().as_ptr() };
            (descriptor.owner.accessible_bytes().to_vec(), true)
        }
    };
    (header.kind(), window.bit_len, bytes, leased)
}

#[test]
fn exact_bitstring_payload_rejects_extent_and_nonzero_trailing_bits() {
    for (bytes, bit_len, expected) in [
        (
            vec![0x80],
            0,
            OwnedBitstringBytesRejection::ByteExtentMismatch {
                expected: 0,
                observed: 1,
            },
        ),
        (
            vec![0x80],
            9,
            OwnedBitstringBytesRejection::ByteExtentMismatch {
                expected: 2,
                observed: 1,
            },
        ),
        (
            vec![0x81],
            1,
            OwnedBitstringBytesRejection::NonZeroTrailingBits { unused_bits: 7 },
        ),
        (
            vec![0xff],
            7,
            OwnedBitstringBytesRejection::NonZeroTrailingBits { unused_bits: 1 },
        ),
        (
            vec![0xa5, 0x81],
            9,
            OwnedBitstringBytesRejection::NonZeroTrailingBits { unused_bits: 7 },
        ),
    ] {
        let observed = match OwnedBitstringBytes::try_from_vec(bytes, bit_len) {
            Ok(_) => panic!("a malformed bit payload must reject"),
            Err(rejection) => rejection,
        };
        assert_eq!(observed, expected);
    }
    for (bytes, bit_len) in [
        (Vec::new(), 0),
        (vec![0x80], 1),
        (vec![0xfe], 7),
        (vec![0xa5], 8),
        (vec![0xa5, 0x80], 9),
    ] {
        assert!(OwnedBitstringBytes::try_from_vec(bytes, bit_len).is_ok());
    }
}

#[test]
fn direct_term_builder_preserves_exact_bit_extent_and_storage_threshold() {
    let mut partial_511 = vec![0x5a; 64];
    *partial_511.last_mut().unwrap() &= 0xfe;
    let cases = [
        (vec![0x80], 1, ObjectKind::BitBinary, false),
        (vec![0xfe], 7, ObjectKind::BitBinary, false),
        (vec![0xa5], 8, ObjectKind::Binary, false),
        (vec![0xa5, 0x80], 9, ObjectKind::BitBinary, false),
        (partial_511, 511, ObjectKind::BitBinary, false),
        (vec![0x5a; 64], 512, ObjectKind::Binary, false),
        (
            {
                let mut bytes = vec![0x5a; 65];
                *bytes.last_mut().unwrap() = 0x80;
                bytes
            },
            513,
            ObjectKind::BitBinary,
            true,
        ),
    ];
    for (bytes, bit_len, expected_kind, expected_leased) in cases {
        let domain = Domain::new();
        let mut owner = RegionSetOwner::build(&domain.lease, FreshB5Input::empty()).unwrap();
        let expected = bytes.clone();
        let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
            assert!(roots.is_empty());
            let payload = OwnedBitstringBytes::try_from_vec(bytes, bit_len).unwrap();
            let bitstring = builder.bitstring(payload)?;
            builder.select_result(bitstring)
        })
        .unwrap()
        .prepare_same_vm_process_term_build(
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
        )
        .unwrap();
        let commit = owner
            .install_prepared_term_build(
                &domain.lease,
                Box::new([]),
                RegionSetFragmentInstallVHeapBase {
                    young_binary_words: 11,
                    old_binary_words: 17,
                },
                plan,
            )
            .unwrap();
        assert_eq!(
            built_bitstring_snapshot(&owner, commit.exported_root),
            (expected_kind, bit_len, expected.clone(), expected_leased)
        );
        assert_eq!(
            commit.replacement_young_binary_words,
            11 + if expected_leased {
                expected.len() / BEAM_WORD_BYTES
            } else {
                0
            }
        );
        assert_eq!(commit.replacement_old_binary_words, 17);
        owner.close();
    }
}

#[test]
fn direct_bitstring_owner_preparation_and_install_failure_preserve_authority() {
    let domain = Domain::new();
    let owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let young = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let old = owner
        .direct_execution_word_for_test(DirectSpace::Old, 0, DirectKind::Cons)
        .unwrap();
    let before = owner_projection_state(&owner);
    let leased_payload = || {
        let mut bytes = vec![0x5a; 65];
        *bytes.last_mut().unwrap() = 0x80;
        OwnedBitstringBytes::try_from_vec(bytes, 513).unwrap()
    };

    arm_prepared_owner_allocation_fault();
    let rejected = PreparedTermBuildPlan::build(0, |builder, _roots| {
        let bitstring = builder.bitstring(leased_payload())?;
        builder.select_result(bitstring)
    });
    assert!(matches!(
        rejected,
        Err(RegionSetTermBuildRejection::Allocation)
    ));
    assert_eq!(owner_projection_state(&owner), before);
    let identity = owner.root_scan_identity(&domain.lease).unwrap();
    for root in [young, old] {
        owner.shallow_validate_root_word(&identity, root).unwrap();
    }

    let plan = PreparedTermBuildPlan::build(0, |builder, _roots| {
        let bitstring = builder.bitstring(leased_payload())?;
        builder.select_result(bitstring)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let mut empty_owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let empty_before = owner_projection_state(&empty_owner);
    arm_exact_box_overcapacity_fault();
    let rejected = empty_owner.install_prepared_term_build(
        &domain.lease,
        Box::new([]),
        RegionSetFragmentInstallVHeapBase {
            young_binary_words: 23,
            old_binary_words: 29,
        },
        plan,
    );
    assert_eq!(
        rejected.unwrap_err(),
        RegionSetTermBuildRejection::Allocation
    );
    assert_eq!(owner_projection_state(&empty_owner), empty_before);
    empty_owner.close();
    assert_eq!(owner_projection_state(&owner), before);
    let identity = owner.root_scan_identity(&domain.lease).unwrap();
    for root in [young, old] {
        owner.shallow_validate_root_word(&identity, root).unwrap();
    }
    owner.close();
}

#[test]
fn direct_term_builder_selects_exact_inline_and_leased_binary_storage() {
    for (bytes, expected_leased) in [
        (Vec::new(), false),
        (vec![0xa5], false),
        ((0_u8..60).collect::<Vec<_>>(), false),
        ((0_u8..65).collect::<Vec<_>>(), true),
    ] {
        let domain = Domain::new();
        let mut owner = RegionSetOwner::build(&domain.lease, FreshB5Input::empty()).unwrap();
        let expected = bytes.clone();
        let expected_imported_words = if expected_leased {
            bytes.len() / BEAM_WORD_BYTES
        } else {
            0
        };
        let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
            assert!(roots.is_empty());
            let binary = builder.binary(OwnedBinaryBytes::from_vec(bytes))?;
            builder.select_result(binary)
        })
        .unwrap()
        .prepare_same_vm_process_term_build(
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
        )
        .unwrap();
        let commit = owner
            .install_prepared_term_build(
                &domain.lease,
                Box::new([]),
                RegionSetFragmentInstallVHeapBase {
                    young_binary_words: 11,
                    old_binary_words: 17,
                },
                plan,
            )
            .unwrap();
        assert_eq!(
            built_binary_snapshot(&owner, commit.exported_root),
            (expected, expected_leased)
        );
        assert_eq!(
            commit.replacement_young_binary_words,
            11 + expected_imported_words
        );
        assert_eq!(commit.replacement_old_binary_words, 17);
        owner.close();
    }
}

#[test]
fn fitting_binary_context_build_preserves_roots_reserve_and_refusal() {
    let domain = Domain::new();
    let bytes = (0_u8..160).collect::<Vec<_>>();
    let input = FreshB5Input {
        young: FreshDirectInput {
            words: leased_binary_words(
                ObjectKind::Binary,
                0,
                1_280,
                1,
                DescriptorSlotGeneration::INITIAL,
            )
            .into_boxed_slice(),
            starts: Box::new([
                DirectStartShape::Boxed,
                DirectStartShape::Interior,
                DirectStartShape::Interior,
                DirectStartShape::Interior,
                DirectStartShape::Interior,
                DirectStartShape::Interior,
            ]),
            capacity: 64,
        },
        old: direct_input_with_capacity(2, 2, DirectStartShape::Boxed),
        resident_descriptors: Box::new([Some(binary_storage_lease(
            BinaryLeaseGeneration::Young,
            BinaryStorage::ordinary(bytes.clone().into()),
        ))]),
        hamt_descriptors: Box::new([]),
        descriptor_capacity: 8,
    };
    let mut owner = RegionSetOwner::build(&domain.lease, input).unwrap();
    let binary = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let tuple = owner
        .direct_execution_word_for_test(DirectSpace::Old, 0, DirectKind::Boxed)
        .unwrap();
    // A real stopped resident growth backs the already selected spare
    // directory slots. Fresh owner density remains unchanged.
    let grown = owner
        .grow_stopped_inner(
            Some(&domain.lease),
            Box::new([binary, tuple]),
            B5Growth {
                young_capacity: 128,
                old_capacity: 2,
                cold_capacity: 16,
            },
            RelocationFaultSelector::default(),
        )
        .unwrap_or_else(|failure| panic!("resident fixture growth: {:?}", failure.rejection));
    owner = grown.owner;
    let binary = grown.roots[0];
    let tuple = grown.roots[1];
    let resident_bytes = owner.requested_bytes().unwrap();
    let source = LiveB5Source::open(&owner).unwrap();
    assert!(
        source.unused_record_reserve().unwrap()
            >= B5LayoutPlan::resident_record_reserve(source.descriptor, 0).unwrap()
    );
    drop(source);
    let base = RegionSetFragmentInstallVHeapBase {
        young_binary_words: bytes.len() / BEAM_WORD_BYTES,
        old_binary_words: 0,
    };
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let (resource, _close_calls, _drops) = resource_fixture(None);
    let first = fragments.sealed_resource(resource.clone(), 1);
    let transit = owner
        .prepare_fragment_heap_copy_transit(&domain.lease, first)
        .unwrap();
    let before_import_reserve = LiveB5Source::open(&owner)
        .unwrap()
        .unused_record_reserve()
        .unwrap();
    let single = owner
        .install_fragment_copy_inner(
            &domain.lease,
            Box::new([binary, tuple]),
            transit,
            base,
            Some(1),
            None,
            FragmentHeapCopyFaultSelector::default(),
        )
        .unwrap_or_else(|failure| panic!("single resident import: {:?}", failure.rejection));
    owner = single.owner;
    assert_eq!(owner.requested_bytes().unwrap(), resident_bytes);
    let after_single_reserve = LiveB5Source::open(&owner)
        .unwrap()
        .unused_record_reserve()
        .unwrap();
    assert_eq!(
        before_import_reserve - after_single_reserve,
        size_of::<ResidentResourceDescriptor>()
    );
    assert_eq!(
        single.replacement_young_binary_words,
        base.young_binary_words
    );
    let mut roots = single.existing_roots.into_vec();
    roots.extend(single.exported_roots);
    let mut transits = Vec::new();
    for _ in 0..2 {
        let fragment = fragments.sealed_resource(resource.clone(), 1);
        transits.push(
            owner
                .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
                .unwrap(),
        );
    }
    drop(resource);
    let batch = owner
        .install_multi_fragment_copy_inner(
            &domain.lease,
            roots.into_boxed_slice(),
            transits,
            2,
            base,
            &OwnedTermImportBatchFaultSelector::default(),
        )
        .unwrap_or_else(|failure| panic!("batch resident import: {:?}", failure.rejection));
    owner = batch.owner;
    assert_eq!(owner.requested_bytes().unwrap(), resident_bytes);
    assert_eq!(
        after_single_reserve
            - LiveB5Source::open(&owner)
                .unwrap()
                .unused_record_reserve()
                .unwrap(),
        2 * size_of::<ResidentResourceDescriptor>()
    );
    assert_eq!(
        batch.replacement_young_binary_words,
        base.young_binary_words
    );
    let mut roots = batch.existing_roots.into_vec();
    roots.extend(batch.exported_roots);
    let roots = roots.into_boxed_slice();
    // A fitting float retains the original typed record reserve and roots.
    let float = PreparedTermBuildPlan::build(0, |builder, _roots| {
        let result = builder.float(1.25)?;
        builder.select_result(result)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(roots.len(), Box::new([])).unwrap(),
    )
    .unwrap();
    let original_roots = roots.clone();
    let before_float = owner_projection_state(&owner);
    let commit = owner
        .install_prepared_term_build(&domain.lease, roots, base, float)
        .unwrap();
    assert!(commit.rewritten_existing_roots.is_none());
    assert_eq!(
        owner_projection_state(&owner).base_address,
        before_float.base_address
    );
    let roots = original_roots;
    let before = owner_projection_state(&owner);
    let before_base = owner.live_base_and_layout().unwrap().0;
    let before_bytes = owner.requested_bytes().unwrap();
    let source = owner
        .with_owner_term_ref(roots[0], |term| {
            term.prepare_binary_match_source().unwrap().unwrap()
        })
        .unwrap();
    let PreparedResidentBinaryMatchBacking::Leased { descriptor, .. } = &source.backing else {
        panic!("the fixture keeps the original binary backing");
    };
    let backing = descriptor.owner.storage().refc_info().id;
    // Local fun values carry OTP's normalized creator identity, as in
    // the existing same-VM local-fun build fixtures.
    let creator = domain.vm.mint_pid(0, 0).unwrap();
    let local_pid = domain.vm.mint_pid(101, 3).unwrap();
    let local_ref = domain.vm.mint_ref_words(&[173, 0, 7]).unwrap();
    let node = Atom::known("append-qualified@identity.test");
    let external_pid = Pid::external(erly_symbols::Pid::new(node.clone(), 7, 3, 41));
    let external_ref = Ref::external(erly_symbols::Ref::new(node.clone(), 41, &[5, 6, 7]).unwrap());
    struct AppendPayload(Arc<AtomicUsize>);
    impl Drop for AppendPayload {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }
    let payload_drops = Arc::new(AtomicUsize::new(0));
    let program = Arc::new(AppendPayload(Arc::clone(&payload_drops)));
    let payload_probe = Arc::downgrade(&program);
    let magic_payload = MagicPayload::new(program);
    let magic_identity = domain.vm.mint_ref_words(&[179, 0, 7]).unwrap();
    let make_plan = || {
        PreparedTermBuildPlan::build(0, |builder, _roots| {
            let context = builder.binary_match_context(&source)?;
            let fun = builder.loaded_local_fun(
                Atom::known("append_fixture"),
                Atom::known("captured"),
                creator.clone(),
                1,
                7,
                5,
                5,
                91,
                None,
                &[context],
            )?;
            let pid = builder.pid(local_pid.clone())?;
            let reference = builder.reference(local_ref.clone())?;
            let external_pid = builder.pid(external_pid.clone())?;
            let external_ref = builder.reference(external_ref.clone())?;
            let magic = builder.magic_reference(magic_identity.clone(), magic_payload.clone())?;
            let shared_tail = builder.cons(fun, magic)?;
            let shared_list = builder.cons(context, shared_tail)?;
            let result = builder.tuple(&[
                context,
                fun,
                pid,
                reference,
                external_pid,
                external_ref,
                magic,
                shared_list,
            ])?;
            builder.select_result(result)
        })
        .unwrap()
        .prepare_same_vm_process_term_build(
            |atom| -> Result<AtomIndex, core::convert::Infallible> {
                Ok(atom_registry::intern_atom(&atom))
            },
            TermBuildRootMap::from_complete_inventory_ordinals(roots.len(), Box::new([])).unwrap(),
        )
        .unwrap()
    };
    let foreign = Domain::new();
    let foreign_plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let result = builder.pid(foreign.vm.mint_pid(101, 3).unwrap())?;
        builder.select_result(result)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(roots.len(), Box::new([])).unwrap(),
    )
    .unwrap();
    let refusal = owner
        .install_prepared_term_build(&domain.lease, roots.clone(), base, foreign_plan)
        .unwrap_err();
    assert_eq!(refusal, RegionSetTermBuildRejection::PidIdentity);
    assert_eq!(owner_projection_state(&owner), before);
    domain.vm.fail_next_node_identity_admission();
    let refusal = owner
        .install_prepared_term_build(&domain.lease, roots.clone(), base, make_plan())
        .unwrap_err();
    assert_eq!(refusal, RegionSetTermBuildRejection::Allocation);
    assert_eq!(owner_projection_state(&owner), before);
    assert_eq!(domain.vm.retained_node_identity_count(&node), 0);
    let mut refused = make_plan();
    refused.root = usize::MAX;
    match owner.try_install_prepared_term_tail(&domain.lease, &roots, &mut refused, base) {
        Err(error) => assert_eq!(error, RegionSetTermBuildRejection::InvalidBuiltTerm),
        Ok(_) => panic!("the malformed result ordinal must refuse before publication"),
    }
    assert_eq!(owner_projection_state(&owner), before);
    let borrowed_magic = refused
        .nodes
        .iter()
        .find_map(|node| match node {
            TermBuildNode::MagicRef { descriptor } => descriptor.as_ref(),
            _ => None,
        })
        .expect("the refused plan still owns its unconsumed magic descriptor");
    assert!(
        borrowed_magic
            .get()
            .payload
            .downcast_ref::<AppendPayload>()
            .is_some()
    );
    assert_eq!(payload_drops.load(Ordering::Relaxed), 0);
    drop(refused);
    assert_eq!(domain.vm.retained_node_identity_count(&node), 0);
    let appended = owner
        .install_prepared_term_build(&domain.lease, roots.clone(), base, make_plan())
        .unwrap();
    assert!(appended.rewritten_existing_roots.is_none());
    assert_eq!(owner.live_base_and_layout().unwrap().0, before_base);
    assert_eq!(owner.requested_bytes().unwrap(), before_bytes);
    assert!(owner.requested_bytes().unwrap() >= resident_bytes);
    assert_eq!(
        appended.replacement_young_binary_words,
        base.young_binary_words * 2
    );
    for root in roots {
        owner.with_owner_term_ref(root, |_| ()).unwrap();
    }
    let result = owner
        .with_owner_term_ref(appended.exported_root, |term| {
            assert_eq!(term.tuple_arity().unwrap(), Some(8));
            term.with_tuple_element(1, |fun| {
                let metadata = fun.fun_metadata().unwrap().unwrap();
                assert_eq!(metadata.creator, Some(creator));
                assert_eq!(metadata.environment_len, 1);
                assert_eq!(metadata.fun_label, 7);
            })
            .unwrap()
            .unwrap();
            for (index, expected) in [(2, &local_pid), (4, &external_pid)] {
                term.with_tuple_element(index, |pid| {
                    pid.with_pid(|identity| assert_eq!(identity, expected))
                        .unwrap()
                        .unwrap();
                })
                .unwrap()
                .unwrap();
            }
            for (index, expected) in [(3, &local_ref), (5, &external_ref)] {
                term.with_tuple_element(index, |reference| {
                    reference
                        .with_ordinary_ref(|identity| assert_eq!(identity, expected))
                        .unwrap()
                        .unwrap();
                })
                .unwrap()
                .unwrap();
            }
            term.with_tuple_element(6, |magic| {
                magic
                    .with_magic_ref(|identity, payload| {
                        assert_eq!(identity, &magic_identity);
                        assert!(payload.downcast_ref::<AppendPayload>().is_some());
                    })
                    .unwrap()
                    .unwrap();
            })
            .unwrap()
            .unwrap();
            term.with_tuple_element(7, |list| {
                list.with_cons(|head, tail| {
                    assert_eq!(head.copy_aligned_bitstring_bytes().unwrap().unwrap(), bytes);
                    tail.with_cons(|fun, magic| {
                        assert_eq!(fun.fun_metadata().unwrap().unwrap().environment_len, 1);
                        magic
                            .with_magic_ref(|identity, payload| {
                                assert_eq!(identity, &magic_identity);
                                assert!(payload.downcast_ref::<AppendPayload>().is_some());
                            })
                            .unwrap()
                            .unwrap();
                    })
                    .unwrap()
                    .unwrap();
                })
                .unwrap()
                .unwrap();
            })
            .unwrap()
            .unwrap();
            term.with_tuple_element(0, |context| {
                assert_eq!(
                    context.copy_aligned_bitstring_bytes().unwrap().unwrap(),
                    bytes
                );
                context.prepare_binary_match_source().unwrap().unwrap()
            })
            .unwrap()
            .unwrap()
        })
        .unwrap();
    let PreparedResidentBinaryMatchBacking::Leased { descriptor, .. } = &result.backing else {
        panic!("the match context retains the same complete binary owner");
    };
    assert_eq!(descriptor.owner.storage().refc_info().id, backing);
    assert_eq!(descriptor.owner.retained_byte_charge(), bytes.len());
    assert_eq!(domain.vm.retained_node_identity_count(&node), 2);
    drop(magic_payload);
    assert!(payload_probe.upgrade().is_some());
    assert_eq!(payload_drops.load(Ordering::Relaxed), 0);
    owner.close();
    assert!(payload_probe.upgrade().is_none());
    assert_eq!(payload_drops.load(Ordering::Relaxed), 1);
    assert_eq!(domain.vm.retained_node_identity_count(&node), 0);
}

#[test]
fn binary_match_slice_pins_active_backing_without_losing_writer_charge() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let bytes = (0_u8..160).collect::<Vec<_>>();
    let placeholder = OwnedBitstringBytes::try_from_vec(bytes.clone(), 1_280).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _roots| {
        let binary = builder
            .active_writable_from_placeholder(&placeholder, RegionSetWritableAppendMode::Private)?;
        builder.select_result(binary)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let original = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap();
    let source = owner
        .with_owner_term_ref(original.exported_root, |term| {
            term.prepare_binary_match_source().unwrap().unwrap()
        })
        .unwrap();
    let PreparedResidentBinaryMatchBacking::Leased { descriptor, .. } = &source.backing else {
        panic!("the accumulator retains its backing allocation");
    };
    descriptor.validate().unwrap();
    assert_eq!(descriptor.owner.retained_byte_charge(), bytes.len());
    let backing_id = descriptor.owner.storage().refc_info().id;
    assert!(original.replacement_young_binary_words > bytes.len() / BEAM_WORD_BYTES);
    let plan = PreparedTermBuildPlan::build(1, |builder, _roots| {
        let slice = builder.binary_match_value(
            &source,
            &PreparedResidentBinaryMatchValue::Binary {
                bit_start: 128,
                bit_len: 640,
            },
        )?;
        builder.select_result(slice)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([0])).unwrap(),
    )
    .unwrap();
    let slice = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([original.exported_root]),
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: original.replacement_young_binary_words,
                old_binary_words: original.replacement_old_binary_words,
            },
            plan,
        )
        .unwrap();
    assert_eq!(
        owner
            .with_owner_term_ref(slice.exported_root, |term| {
                term.copy_aligned_bitstring_bytes().unwrap().unwrap()
            })
            .unwrap(),
        bytes[16..96],
    );
    let sliced_source = owner
        .with_owner_term_ref(slice.exported_root, |term| {
            term.prepare_binary_match_source().unwrap().unwrap()
        })
        .unwrap();
    let PreparedResidentBinaryMatchBacking::Leased {
        descriptor,
        bit_start,
    } = &sliced_source.backing
    else {
        panic!("the slice retains the original backing");
    };
    descriptor.validate().unwrap();
    assert!(!descriptor.writable_active);
    assert_eq!(*bit_start, 128);
    assert_eq!(descriptor.owner.storage().refc_info().id, backing_id);
    assert_eq!(descriptor.owner.retained_byte_charge(), bytes.len());
    assert_eq!(
        slice.replacement_young_binary_words,
        original.replacement_young_binary_words + bytes.len() / BEAM_WORD_BYTES,
    );
    // A large byte-sized tail beginning between bytes must retain its
    // window rather than repack, and must not advance the live cursor.
    let mut context_source = sliced_source;
    context_source.bit_position = 3;
    context_source.bit_end = 635;
    let prepare = |plan: PreparedTermBuildPlan| {
        plan.prepare_same_vm_process_term_build(
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([0])).unwrap(),
        )
        .unwrap()
    };
    let context_plan = prepare(
        PreparedTermBuildPlan::build(1, |builder, _| {
            let context = builder.binary_match_context(&context_source)?;
            builder.select_result(context)
        })
        .unwrap(),
    );
    let context = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([slice.exported_root]),
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: slice.replacement_young_binary_words,
                old_binary_words: slice.replacement_old_binary_words,
            },
            context_plan,
        )
        .unwrap();
    let tail_source = owner
        .with_owner_term_ref(context.exported_root, |term| {
            term.prepare_binary_match_source().unwrap().unwrap()
        })
        .unwrap();
    let tail_plan = prepare(
        PreparedTermBuildPlan::build(1, |builder, _| {
            let tail = builder.binary_match_tail(&tail_source)?;
            builder.select_result(tail)
        })
        .unwrap(),
    );
    let tail = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([context.exported_root]),
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: context.replacement_young_binary_words,
                old_binary_words: context.replacement_old_binary_words,
            },
            tail_plan,
        )
        .unwrap();
    let saved_context = tail
        .rewritten_existing_roots
        .as_ref()
        .map_or(context.exported_root, |roots| roots[0]);
    owner
        .with_owner_term_ref(saved_context, |term| {
            let unchanged = term.prepare_binary_match_source().unwrap().unwrap();
            assert_eq!(unchanged.bit_position(), 3);
            assert_eq!(unchanged.bit_end(), 635);
        })
        .unwrap();
    owner
        .with_owner_term_ref(tail.exported_root, |term| {
            assert_eq!(term.bitstring_bit_len().unwrap(), Some(632));
            let expected = bytes[16..96]
                .windows(2)
                .map(|pair| (pair[0] << 3) | (pair[1] >> 5))
                .collect::<Vec<_>>();
            assert_eq!(term.as_binary_bytes().unwrap().unwrap(), expected);
            let normalized = term.prepare_binary_match_source().unwrap().unwrap();
            let PreparedResidentBinaryMatchBacking::Leased {
                descriptor,
                bit_start,
            } = &normalized.backing
            else {
                panic!("large unaligned tail retains the source backing");
            };
            assert_eq!(*bit_start, 131);
            assert_eq!(descriptor.owner.storage().refc_info().id, backing_id);
            assert_eq!(descriptor.owner.retained_byte_charge(), bytes.len());
        })
        .unwrap();
    assert_eq!(
        tail.replacement_young_binary_words,
        context.replacement_young_binary_words + bytes.len() / BEAM_WORD_BYTES
    );
    // OTP erl_bits.c retains large sub-bitstrings at the original offset
    // even when their visible bit count is byte-sized. The Rust retained-
    // range normalization API remains a separate projection.
    let extraction_plan = prepare(
        PreparedTermBuildPlan::build(1, |builder, roots| {
            let value = builder.binary_match_value_from_root(
                roots.get(0).unwrap(),
                &tail_source,
                &PreparedResidentBinaryMatchValue::Binary {
                    bit_start: 3,
                    bit_len: 632,
                },
            )?;
            builder.select_result(value)
        })
        .unwrap(),
    );
    let extraction = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([saved_context]),
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: tail.replacement_young_binary_words,
                old_binary_words: tail.replacement_old_binary_words,
            },
            extraction_plan,
        )
        .unwrap();
    owner
        .with_owner_term_ref(extraction.exported_root, |term| {
            let source = term.prepare_binary_match_source().unwrap().unwrap();
            let PreparedResidentBinaryMatchBacking::Leased {
                descriptor,
                bit_start,
            } = &source.backing
            else {
                panic!("large match keeps its original lease");
            };
            assert_eq!(*bit_start, 131);
            assert_eq!(source.bit_len, 632);
            assert_eq!(descriptor.owner.storage().refc_info().id, backing_id);
            assert_eq!(descriptor.owner.retained_byte_charge(), bytes.len());
        })
        .unwrap();
    let detached = owner
        .detach_fragment_root_batch(&domain.lease, &[extraction.exported_root])
        .unwrap();
    assert_eq!(detached.report.manifest_leases, 1);
    owner.close();
}

#[test]
fn active_writable_build_publishes_one_epoch_qualified_empty_lease() {
    for fitting in [false, true] {
        let domain = Domain::new();
        let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        if fitting {
            // Reserve real resident tail capacity through the existing stopped
            // growth transaction, without inventing a descriptor or root.
            let grown = owner
                .grow_stopped_inner(
                    Some(&domain.lease),
                    Box::new([]),
                    B5Growth {
                        young_capacity: 64,
                        old_capacity: 0,
                        cold_capacity: 4,
                    },
                    RelocationFaultSelector::default(),
                )
                .unwrap_or_else(|failure| panic!("writer tail reserve: {:?}", failure.rejection));
            owner = grown.owner;
        }
        let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
            assert!(roots.is_empty());
            let writable = builder.active_writable_binary(257)?;
            builder.select_result(writable)
        })
        .unwrap()
        .prepare_same_vm_process_term_build(
            |_atom| -> Result<AtomIndex, core::convert::Infallible> {
                unreachable!("the writable plan contains no atoms")
            },
            TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
        )
        .unwrap();
        let before = owner_projection_state(&owner);
        let before_identity = owner.owner_identity().unwrap();
        let expected_backing = match &plan.nodes[0] {
            TermBuildNode::Binary {
                payload: Some(TermBuildBinaryPayload::Leased(lease)),
                ..
            } => lease.owner.root_identity(),
            _ => panic!("the prepared writer retains its exact carrier"),
        };
        let commit = if fitting {
            // Overflow rejects after staging but before publication, returning
            // the same prepared owner and writer epoch for a genuine retry.
            let (plan, rejection) = match owner.try_install_prepared_term_tail_build(
                &domain.lease,
                &[],
                plan,
                RegionSetFragmentInstallVHeapBase {
                    young_binary_words: usize::MAX,
                    old_binary_words: 0,
                },
            ) {
                Err(failure) => failure,
                Ok(_) => panic!("the fresh carrier charge must overflow before publication"),
            };
            assert_eq!(rejection, RegionSetTermBuildRejection::Capacity);
            assert_eq!(owner_projection_state(&owner), before);
            match &plan.nodes[0] {
                TermBuildNode::Binary {
                    payload: Some(TermBuildBinaryPayload::Leased(lease)),
                    ..
                } => {
                    assert_eq!(lease.owner.root_identity(), expected_backing);
                    assert_eq!(lease.writable_epoch, 1);
                    assert!(lease.writable_active);
                }
                _ => panic!("refusal preserves the prepared carrier"),
            }
            match owner.try_install_prepared_term_tail_build(
                &domain.lease,
                &[],
                plan,
                RegionSetFragmentInstallVHeapBase::default(),
            ) {
                Ok(Ok(commit)) => commit,
                Ok(Err(_plan)) => panic!("the reserved writer must fit"),
                Err((_plan, rejection)) => panic!("fitting writer: {rejection:?}"),
            }
        } else {
            let plan = match owner.try_install_prepared_term_tail_build(
                &domain.lease,
                &[],
                plan,
                RegionSetFragmentInstallVHeapBase::default(),
            ) {
                Ok(Err(plan)) => plan,
                Ok(Ok(_)) => panic!("a header-only owner has no writer tail capacity"),
                Err((_plan, rejection)) => {
                    panic!("writer capacity refusal: {rejection:?}")
                }
            };
            assert_eq!(owner_projection_state(&owner), before);
            match &plan.nodes[0] {
                TermBuildNode::Binary {
                    payload: Some(TermBuildBinaryPayload::Leased(lease)),
                    ..
                } => {
                    assert_eq!(lease.owner.root_identity(), expected_backing);
                    assert_eq!(lease.writable_epoch, 1);
                }
                _ => panic!("capacity refusal preserves the prepared carrier"),
            }
            owner
                .install_prepared_term_build(
                    &domain.lease,
                    Box::new([]),
                    RegionSetFragmentInstallVHeapBase::default(),
                    plan,
                )
                .unwrap()
        };
        assert_eq!(commit.replacement_young_binary_words, 257 / BEAM_WORD_BYTES);
        assert_eq!(commit.replacement_old_binary_words, 0);
        if fitting {
            assert!(commit.rewritten_existing_roots.is_none());
            assert_eq!(owner.owner_identity().unwrap(), before_identity);
        }
        let source = LiveB5Source::open(&owner).unwrap();
        let DecodedExecutionWord::Direct(reference) = commit.exported_root.decode().unwrap() else {
            panic!("an active writable root must be one direct binary window")
        };
        let (space, index, kind) = source
            .direct_coordinate(reference, RelocationWordLocation::Root(0))
            .unwrap();
        assert_eq!(kind, DirectKind::Boxed);
        let header = match source.word(space, index).unwrap().decode_control().unwrap() {
            ObjectStorageControl::Header(header) => header,
            _ => panic!("an active writable root starts with its object header"),
        };
        let window = source.validate_binary_window(space, index, header).unwrap();
        assert_eq!(window.bit_len, 0);
        assert_eq!(window.bit_start, Some(0));
        assert_eq!(window.active_writable_epoch, Some(1));
        let lease = window.lease.expect("the empty active value stays leased");
        let (_, plan, record) = source.record_pointer(lease.slot_index).unwrap();
        assert_eq!(plan.kind, DescriptorRecordKind::ResidentBinaryLease);
        let descriptor = unsafe { &*record.cast::<ResidentBinaryLeaseDescriptor>().as_ptr() };
        assert_eq!(descriptor.writable_epoch, 1);
        assert!(descriptor.writable_active);
        assert!(descriptor.owner.is_active_writable_storage());
        assert_eq!(descriptor.owner.accessible_bytes(), &[] as &[u8]);
        assert_eq!(descriptor.owner.retained_byte_charge(), 257);
        owner
            .with_owner_term_ref(commit.exported_root, |binary| {
                assert_eq!(binary.bitstring_referenced_byte_size().unwrap(), Some(257));
            })
            .unwrap();

        let assert_original_is_current = |owner: &RegionSetOwner| {
            let source = LiveB5Source::open(owner).unwrap();
            let DecodedExecutionWord::Direct(reference) = commit.exported_root.decode().unwrap()
            else {
                panic!("the retained active root must remain direct")
            };
            let (space, index, _) = source
                .direct_coordinate(reference, RelocationWordLocation::Root(0))
                .unwrap();
            let header = match source.word(space, index).unwrap().decode_control().unwrap() {
                ObjectStorageControl::Header(header) => header,
                _ => panic!("the retained active root must remain initialized"),
            };
            let window = source.validate_binary_window(space, index, header).unwrap();
            assert_eq!(window.active_writable_epoch, Some(1));
            assert_eq!(window.bit_len, 0);
            let lease = window.lease.unwrap();
            let (_, _, record) = source.record_pointer(lease.slot_index).unwrap();
            let descriptor = unsafe { &*record.cast::<ResidentBinaryLeaseDescriptor>().as_ptr() };
            assert_eq!(descriptor.writable_epoch, 1);
            assert!(descriptor.writable_active);
            assert_eq!(descriptor.owner.accessible_bytes(), &[] as &[u8]);
            assert_eq!(descriptor.owner.retained_byte_charge(), 257);
        };

        arm_active_writable_allocation_fault();
        let allocation_rejection = match PreparedTermBuildPlan::build(0, |builder, _roots| {
            let writable = builder.active_writable_binary(64)?;
            builder.select_result(writable)
        }) {
            Ok(_) => panic!("the injected active-owner allocation fault must reject"),
            Err(rejection) => rejection,
        };
        assert_eq!(
            allocation_rejection,
            RegionSetTermBuildRejection::Allocation
        );
        assert_original_is_current(&owner);

        arm_exact_box_overcapacity_fault();
        let seal_rejection = match PreparedTermBuildPlan::build(0, |builder, _roots| {
            let writable = builder.active_writable_binary(64)?;
            builder.select_result(writable)
        }) {
            Ok(_) => panic!("the injected active plan seal fault must reject"),
            Err(rejection) => rejection,
        };
        assert_eq!(seal_rejection, RegionSetTermBuildRejection::Allocation);
        assert_original_is_current(&owner);
        owner.close();
    }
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

#[test]
fn fresh_writable_finalization_is_exact_and_forces_the_next_append_to_copy() {
    let domain = Domain::new();
    for (bytes, bits, expected_charge) in
        [(Vec::new(), 0, 0), (vec![0x80], 1, 1), (vec![0xa5], 8, 1)]
    {
        for fitting in [false, true] {
            let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
            let retained = if fitting {
                let grown = owner
                    .grow_stopped_inner(
                        Some(&domain.lease),
                        Box::new([]),
                        B5Growth {
                            young_capacity: 64,
                            old_capacity: 0,
                            cold_capacity: 4,
                        },
                        RelocationFaultSelector::default(),
                    )
                    .unwrap_or_else(|failure| {
                        panic!("fresh writer tail reserve: {:?}", failure.rejection)
                    });
                owner = grown.owner;
                let plan = PreparedTermBuildPlan::build(0, |builder, _| {
                    let value = builder.small(37)?;
                    let root = builder.tuple(&[value])?;
                    builder.select_result(root)
                })
                .unwrap()
                .prepare_same_vm_process_term_build(
                    |_atom| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                    TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                )
                .unwrap();
                Some(
                    owner
                        .install_prepared_term_build(
                            &domain.lease,
                            Box::new([]),
                            RegionSetFragmentInstallVHeapBase::default(),
                            plan,
                        )
                        .unwrap()
                        .exported_root,
                )
            } else {
                None
            };
            let writer = if fitting {
                let payload = OwnedBitstringBytes::try_from_vec(bytes.clone(), bits).unwrap();
                let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
                    assert!(roots.is_empty());
                    let writer = builder.fresh_writable_from_placeholder(&payload)?;
                    builder.select_result(writer)
                })
                .unwrap()
                .prepare_same_vm_process_term_build(
                    |_atom| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                    TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                )
                .unwrap();
                let before = owner.owner_identity().unwrap();
                let commit = match owner.try_install_prepared_term_tail_build(
                    &domain.lease,
                    &[],
                    plan,
                    RegionSetFragmentInstallVHeapBase::default(),
                ) {
                    Ok(Ok(commit)) => commit,
                    Ok(Err(_)) => {
                        panic!("the full-extent fresh seed must fit its admitted tail")
                    }
                    Err((_, rejection)) => panic!("fresh seed tail rejected: {rejection:?}"),
                };
                assert!(commit.rewritten_existing_roots.is_none());
                assert_eq!(owner.owner_identity().unwrap(), before);
                commit.exported_root
            } else {
                install_placeholder_writer(
                    &domain,
                    &mut owner,
                    OwnedBitstringBytes::try_from_vec(bytes.clone(), bits).unwrap(),
                    None,
                )
            };
            assert_eq!(
                active_writable_state(&owner, writer),
                (Some(1), 1, true, true, expected_charge, bytes.clone())
            );
            owner.finalize_fresh_writable_binary(writer).unwrap();
            assert_eq!(
                active_writable_state(&owner, writer),
                (Some(1), 1, false, false, expected_charge, bytes.clone())
            );
            owner
                .with_term_ref(&domain.lease, writer, |term| {
                    assert_eq!(term.bitstring_bit_len().unwrap(), Some(bits));
                })
                .unwrap();
            if let Some(root) = retained {
                owner
                    .with_term_ref(&domain.lease, root, |term| {
                        assert_eq!(term.tuple_arity().unwrap(), Some(1));
                        term.with_tuple_element(0, |value| assert_eq!(value.as_small(), Some(37)))
                            .unwrap()
                            .unwrap();
                    })
                    .unwrap();
            }
            if let Some(sibling) = retained {
                // The completed writer remains an original inventory root
                // while its inline destination allocation can still retry.
                let roots = Box::new([writer, sibling]);
                let failure = match owner
                    .collect_stopped_with_fault(roots.clone(), RelocationFaultPoint::BeforeSwap)
                {
                    Err(failure) => failure,
                    Ok(_) => {
                        panic!("finalized roots must encounter the armed relocation fault")
                    }
                };
                assert_eq!(failure.roots.as_ref(), roots.as_ref());
                assert_eq!(
                    active_writable_state(&failure.owner, writer),
                    (Some(1), 1, false, false, expected_charge, bytes.clone())
                );
                let collected =
                    failure
                        .owner
                        .collect_stopped(failure.roots)
                        .unwrap_or_else(|failure| {
                            panic!("completed source retry: {:?}", failure.rejection)
                        });
                owner = collected.owner;
                let writer = collected.roots[0];
                let sibling = collected.roots[1];
                assert_eq!(
                    active_writable_state(&owner, writer),
                    (Some(1), 1, false, false, expected_charge, bytes.clone())
                );
                let plan = owner
                    .with_term_ref(&domain.lease, writer, |term| {
                        let source = term.prepare_binary_match_source().unwrap().unwrap();
                        PreparedTermBuildPlan::build(0, |builder, _| {
                            let value = builder.binary_match_value(
                                &source,
                                &PreparedResidentBinaryMatchValue::Binary {
                                    bit_start: 0,
                                    bit_len: source.bit_end(),
                                },
                            )?;
                            builder.select_result(value)
                        })
                        .unwrap()
                    })
                    .unwrap()
                    .prepare_same_vm_process_term_build(
                        |_atom| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([]))
                            .unwrap(),
                    )
                    .unwrap();
                let commit = owner
                    .install_prepared_term_build(
                        &domain.lease,
                        Box::new([writer, sibling]),
                        RegionSetFragmentInstallVHeapBase::default(),
                        plan,
                    )
                    .unwrap();
                let roots = commit
                    .rewritten_existing_roots
                    .unwrap_or_else(|| Box::new([writer, sibling]));
                owner
                    .with_term_ref(&domain.lease, commit.exported_root, |term| {
                        let source = term.prepare_binary_match_source().unwrap().unwrap();
                        let PreparedResidentBinaryMatchBacking::Inline(payload) = &source.backing
                        else {
                            panic!("the completed small destination must use inline storage");
                        };
                        assert_eq!(payload.bytes, bytes);
                        assert_eq!(source.bit_end(), bits);
                    })
                    .unwrap();
                owner
                    .with_term_ref(&domain.lease, roots[1], |term| {
                        term.with_tuple_element(0, |value| assert_eq!(value.as_small(), Some(37)))
                            .unwrap()
                            .unwrap();
                    })
                    .unwrap();
            }
            owner.close();
        }
    }

    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let writer = install_placeholder_writer(
        &domain,
        &mut owner,
        OwnedBitstringBytes::try_from_vec(vec![0xa5], 8).unwrap(),
        None,
    );
    owner.finalize_fresh_writable_binary(writer).unwrap();
    let commit = owner
        .install_active_writable_append(
            &domain.lease,
            Box::new([writer]),
            0,
            OwnedBitstringBytes::try_from_vec(vec![0x5a], 8).unwrap(),
            RegionSetWritableAppendMode::Checked,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    assert_eq!(commit.copied_bits, 8);
    assert_eq!(
        active_writable_state(&owner, commit.exported_root),
        (Some(1), 1, true, true, 256, vec![0xa5, 0x5a])
    );
    owner.close();
}

#[test]
fn activated_placeholder_seed_preserves_checked_and_private_capacity_laws() {
    let domain = Domain::new();
    for (mode, bytes, bits, expected_charge) in [
        (RegionSetWritableAppendMode::Checked, vec![0xa5], 8, 256),
        (RegionSetWritableAppendMode::Private, Vec::new(), 0, 0),
        (RegionSetWritableAppendMode::Private, vec![0xa5], 8, 2),
    ] {
        let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let writer = install_placeholder_writer(
            &domain,
            &mut owner,
            OwnedBitstringBytes::try_from_vec(bytes.clone(), bits).unwrap(),
            Some(mode),
        );
        assert_eq!(
            active_writable_state(&owner, writer),
            (Some(1), 1, true, true, expected_charge, bytes)
        );
        owner.close();
    }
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
    let descriptor = unsafe { &*record.cast::<ResidentBinaryLeaseDescriptor>().as_ptr() };
    (
        window.active_writable_epoch,
        descriptor.writable_epoch,
        descriptor.writable_active,
        window
            .active_writable_epoch
            .is_some_and(|epoch| descriptor.admits_writer_epoch(epoch)),
        descriptor.owner.retained_byte_charge(),
        descriptor.owner.accessible_bytes().to_vec(),
    )
}

#[test]
fn active_writable_large_subwindow_reads_without_pin_and_match_admission_pins() {
    let domain = Domain::new();
    let bytes = (0_u8..66).collect::<Vec<_>>();
    let (mut owner, active, leased) = active_writable_fixture(&domain, 256, &bytes, 528);

    assert_eq!(
        owner
            .with_owner_term_ref(active, |binary| binary.as_binary_bytes().unwrap())
            .unwrap(),
        Some(bytes.clone())
    );
    assert_eq!(
        owner
            .with_owner_term_ref(leased, |binary| binary.as_binary_bytes().unwrap())
            .unwrap(),
        Some(bytes[1..].to_vec())
    );
    let (active_epoch, descriptor_epoch, writable, writer_current, charge, _) =
        active_writable_state(&owner, active);
    assert_eq!(active_epoch, Some(1));
    assert_eq!(descriptor_epoch, 1);
    assert!(writable);
    assert!(writer_current);
    assert_eq!(charge, 256);
    let (leased_epoch, leased_descriptor_epoch, leased_writable, writer_current, _, _) =
        active_writable_state(&owner, leased);
    assert_eq!(
        leased_epoch, None,
        "a subwindow never gains writer authority"
    );
    assert_eq!(leased_descriptor_epoch, descriptor_epoch);
    assert!(leased_writable, "subbinary creation does not pin its owner");
    assert!(
        !writer_current,
        "a leased reader never qualifies as a writer"
    );

    assert!(owner.pin_writable_binary_for_match_context(leased).unwrap());
    let (stale_epoch, pinned_epoch, writable, writer_current, pinned_charge, pinned_bytes) =
        active_writable_state(&owner, active);
    assert_eq!(stale_epoch, Some(1));
    assert_eq!(pinned_epoch, 1);
    assert!(!writable);
    assert!(!writer_current);
    assert_eq!(pinned_charge, 66);
    assert_eq!(pinned_bytes, bytes);
    assert_eq!(
        owner
            .with_owner_term_ref(active, |binary| binary.as_binary_bytes().unwrap())
            .unwrap(),
        Some(bytes.clone()),
        "pinning removes writer authority without invalidating an old ACTIVE reader"
    );
    assert_eq!(
        owner
            .with_owner_term_ref(leased, |binary| binary.as_binary_bytes().unwrap())
            .unwrap(),
        Some(bytes[1..].to_vec())
    );
    owner.close();
}

#[test]
fn active_writable_fragment_detach_faults_restore_and_success_pins_persistently() {
    let domain = Domain::new();
    let bytes = vec![0xa5; 65];
    let (mut owner, active, _) = active_writable_fixture(&domain, 256, &bytes, 520);

    for fault in [
        RegionSetFragmentDetachFaultPoint::BinaryCarrierIndexAllocation,
        RegionSetFragmentDetachFaultPoint::ManifestPlanAllocation,
        RegionSetFragmentDetachFaultPoint::AfterManifestOwnerClone(1),
        RegionSetFragmentDetachFaultPoint::RootBackingAllocation,
        RegionSetFragmentDetachFaultPoint::SegmentBackingAllocation,
        RegionSetFragmentDetachFaultPoint::LifecycleManifestAllocation,
        RegionSetFragmentDetachFaultPoint::LifecycleAfterJoin,
        RegionSetFragmentDetachFaultPoint::LifecycleSealPublication,
    ] {
        assert!(
            owner
                .detach_fragment_root_batch_with_fault(&domain.lease, &[active], fault)
                .is_err()
        );
        let (window_epoch, descriptor_epoch, writable, writer_current, charge, observed) =
            active_writable_state(&owner, active);
        assert_eq!(window_epoch, Some(1));
        assert_eq!(descriptor_epoch, 1);
        assert!(writable, "fault {fault:?} must restore writer authority");
        assert!(writer_current);
        assert_eq!(charge, 256);
        assert_eq!(observed, bytes);
    }

    let detached = owner
        .detach_fragment_root_batch(&domain.lease, &[active])
        .unwrap();
    let (window_epoch, descriptor_epoch, writable, writer_current, charge, observed) =
        active_writable_state(&owner, active);
    assert_eq!(window_epoch, Some(1));
    assert_eq!(descriptor_epoch, 1);
    assert!(!writable);
    assert!(!writer_current);
    assert_eq!(charge, 65);
    assert_eq!(observed, bytes);
    drop(detached.fragment);
    let (window_epoch, descriptor_epoch, writable, writer_current, charge, observed) =
        active_writable_state(&owner, active);
    assert_eq!(window_epoch, Some(1));
    assert_eq!(descriptor_epoch, 1);
    assert!(
        !writable,
        "dropping the exported alias never reactivates its source"
    );
    assert!(!writer_current);
    assert_eq!(charge, 65);
    assert_eq!(observed, bytes);
    owner.close();
}

#[test]
fn active_writable_current_append_relocates_before_infallible_mutation_and_conserves_faults() {
    let domain = Domain::new();
    let bytes = (0_u8..65).collect::<Vec<_>>();

    // Reserve a physical tail once, then prove fitting append preserves
    // all published source coordinates and their entry extents.
    let (fitting_owner, active, leased) = active_writable_fixture(&domain, 256, &bytes, 520);
    let before_miss = fitting_owner.root_scan_identity(&domain.lease).unwrap();
    let mut fitting_owner = fitting_owner;
    let (_local_roots, retained_tail) = fitting_owner
        .try_install_nonmoving_active_writable_append(
            &domain.lease,
            Box::new([active]),
            0,
            OwnedBitstringBytes::try_from_vec(vec![0xaa], 8).unwrap(),
            RegionSetWritableAppendMode::Private,
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 256 / BEAM_WORD_BYTES,
                old_binary_words: 0,
            },
        )
        .unwrap()
        .unwrap_err();
    assert_eq!(retained_tail.bytes, vec![0xaa]);
    assert_eq!(retained_tail.bit_len, 8);
    assert!(
        before_miss.same_publication(&fitting_owner.root_scan_identity(&domain.lease).unwrap())
    );
    assert_eq!(active_writable_state(&fitting_owner, active).0, Some(1));
    drop(retained_tail);
    let grown = fitting_owner
        .grow_stopped(
            Box::new([active, leased]),
            B5Growth {
                young_capacity: 64,
                old_capacity: 0,
                cold_capacity: 1,
            },
        )
        .ok()
        .expect("reserve a fitting writable descriptor tail");
    let mut fitting_owner = grown.owner;
    let fitting_roots = grown.roots;
    let before = fitting_owner.root_scan_identity(&domain.lease).unwrap();
    let commit = fitting_owner
        .try_install_nonmoving_active_writable_append(
            &domain.lease,
            Box::new([fitting_roots[0]]),
            0,
            OwnedBitstringBytes::try_from_vec(vec![0x5a], 8).unwrap(),
            RegionSetWritableAppendMode::Private,
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 256 / BEAM_WORD_BYTES,
                old_binary_words: 0,
            },
        )
        .unwrap()
        .unwrap_or_else(|_| panic!("the qualified lexical source fits its reserved tail"));
    assert!(commit.rewritten_existing_roots.is_none());
    assert!(before.same_publication(&fitting_owner.root_scan_identity(&domain.lease).unwrap()));
    assert_eq!(commit.copied_bits, 0);
    assert_eq!(commit.replacement_young_binary_words, 256 / BEAM_WORD_BYTES);
    assert_eq!(commit.replacement_old_binary_words, 0);
    assert!(!commit.retirement_incident);
    for &root in fitting_roots.iter() {
        assert_eq!(
            fitting_owner
                .with_owner_term_ref(root, |binary| binary.as_binary_bytes().unwrap())
                .unwrap(),
            Some(bytes.clone()),
            "fitting append preserves each original alias and its extent"
        );
    }
    let mut expected = bytes.clone();
    expected.push(0x5a);
    assert_eq!(
        active_writable_state(&fitting_owner, fitting_roots[0]),
        (Some(1), 2, true, false, 256, expected.clone())
    );
    assert_eq!(
        active_writable_state(&fitting_owner, commit.exported_root),
        (Some(2), 2, true, true, 256, expected.clone())
    );
    let prior_writer = commit.exported_root;
    let prior_bytes = expected.clone();
    let tail = vec![0x6b; 300];
    let growth = fitting_owner
        .install_active_writable_append(
            &domain.lease,
            Box::new([fitting_roots[0], fitting_roots[1], prior_writer]),
            2,
            OwnedBitstringBytes::try_from_vec(tail.clone(), 2400).unwrap(),
            RegionSetWritableAppendMode::Private,
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: commit.replacement_young_binary_words,
                old_binary_words: 0,
            },
        )
        .unwrap();
    assert!(growth.rewritten_existing_roots.is_none());
    assert!(before.same_publication(&fitting_owner.root_scan_identity(&domain.lease).unwrap()));
    assert_eq!(growth.copied_bits, 528);
    assert_eq!(growth.replacement_young_binary_words, 732 / BEAM_WORD_BYTES);
    assert_eq!(growth.replacement_old_binary_words, 0);
    assert!(!growth.retirement_incident);
    for &root in fitting_roots.iter() {
        assert_eq!(
            fitting_owner
                .with_owner_term_ref(root, |binary| binary.as_binary_bytes().unwrap())
                .unwrap(),
            Some(bytes.clone())
        );
    }
    assert_eq!(
        fitting_owner
            .with_owner_term_ref(prior_writer, |binary| binary.as_binary_bytes().unwrap())
            .unwrap(),
        Some(prior_bytes.clone()),
        "backing growth preserves the prior writer's published extent"
    );
    let mut grown_bytes = prior_bytes;
    grown_bytes.extend(tail);
    assert_eq!(
        active_writable_state(&fitting_owner, prior_writer),
        (Some(2), 3, true, false, 732, grown_bytes.clone())
    );
    assert_eq!(
        active_writable_state(&fitting_owner, growth.exported_root),
        (Some(3), 3, true, true, 732, grown_bytes)
    );
    fitting_owner.close();

    let (mut growth_owner, growth_active, _) = active_writable_fixture(&domain, 65, &bytes, 520);
    let growth_roots = Box::new([growth_active]);
    arm_active_writable_allocation_fault();
    let failure = growth_owner
        .install_active_writable_append(
            &domain.lease,
            growth_roots.clone(),
            0,
            OwnedBitstringBytes::try_from_vec(vec![0x5a], 8).unwrap(),
            RegionSetWritableAppendMode::Private,
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 65 / BEAM_WORD_BYTES,
                old_binary_words: 0,
            },
        )
        .unwrap_err();
    assert_eq!(failure.existing_roots.as_ref(), growth_roots.as_ref());
    assert_eq!(failure.tail.bytes, vec![0x5a]);
    assert_eq!(failure.tail.bit_len, 8);
    assert_eq!(
        failure.rejection,
        RegionSetWritableAppendRejection::Build(RegionSetTermBuildRejection::Allocation)
    );
    assert_eq!(
        active_writable_state(&growth_owner, growth_active),
        (Some(1), 1, true, true, 65, bytes.clone())
    );
    growth_owner.close();

    let (mut owner, active, leased) = active_writable_fixture(&domain, 256, &bytes, 520);
    let roots = Box::new([active, leased]);
    let zero = owner
        .install_active_writable_append(
            &domain.lease,
            roots.clone(),
            0,
            OwnedBitstringBytes::try_from_vec(Vec::new(), 0).unwrap(),
            RegionSetWritableAppendMode::Checked,
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 256 / BEAM_WORD_BYTES,
                old_binary_words: 0,
            },
        )
        .unwrap();
    assert!(zero.rewritten_existing_roots.is_none());
    assert_eq!(zero.exported_root, active);
    assert_eq!(zero.copied_bits, 0);
    assert_eq!(
        active_writable_state(&owner, active),
        (Some(1), 1, true, true, 256, bytes.clone())
    );

    let capacity_failure = owner
        .install_active_writable_append(
            &domain.lease,
            roots.clone(),
            0,
            OwnedBitstringBytes::try_from_vec(vec![0x5a], 8).unwrap(),
            RegionSetWritableAppendMode::Private,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap_err();
    assert_eq!(capacity_failure.existing_roots.as_ref(), roots.as_ref());
    assert_eq!(capacity_failure.tail.bytes, vec![0x5a]);
    assert_eq!(capacity_failure.tail.bit_len, 8);
    assert_eq!(
        capacity_failure.rejection,
        RegionSetWritableAppendRejection::Build(RegionSetTermBuildRejection::Capacity)
    );
    assert_eq!(
        active_writable_state(&owner, active),
        (Some(1), 1, true, true, 256, bytes.clone())
    );

    let commit = owner
        .install_active_writable_append(
            &domain.lease,
            roots,
            0,
            OwnedBitstringBytes::try_from_vec(vec![0x5a], 8).unwrap(),
            RegionSetWritableAppendMode::Private,
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 256 / BEAM_WORD_BYTES,
                old_binary_words: 0,
            },
        )
        .unwrap();
    assert_eq!(commit.copied_bits, 0);
    assert_eq!(commit.replacement_young_binary_words, 256 / BEAM_WORD_BYTES);
    assert!(!commit.retirement_incident);
    let rewritten = commit
        .rewritten_existing_roots
        .expect("a nonzero append relocates the complete root inventory");
    assert_eq!(
        active_writable_state(&owner, rewritten[0]),
        (Some(1), 2, true, false, 256, {
            let mut expected = bytes.clone();
            expected.push(0x5a);
            expected
        })
    );
    assert_eq!(
        owner
            .with_owner_term_ref(rewritten[0], |binary| binary.as_binary_bytes().unwrap())
            .unwrap(),
        Some(bytes.clone()),
        "the relocated source alias keeps its entry extent"
    );
    assert_eq!(
        owner
            .with_owner_term_ref(rewritten[1], |binary| binary.as_binary_bytes().unwrap())
            .unwrap(),
        Some(bytes.clone()),
        "a leased source alias stays readable at its entry extent"
    );
    let mut expected = bytes;
    expected.push(0x5a);
    assert_eq!(
        owner
            .with_owner_term_ref(commit.exported_root, |binary| {
                binary.as_binary_bytes().unwrap()
            })
            .unwrap(),
        Some(expected.clone())
    );
    assert_eq!(
        active_writable_state(&owner, commit.exported_root),
        (Some(2), 2, true, true, 256, expected)
    );
    owner.close();
}

#[test]
fn active_writable_shared_current_append_uses_reserved_tail_with_cow() {
    let domain = Domain::new();
    let bytes = (0_u8..65).collect::<Vec<_>>();
    let mut binary_owner = BinaryOwnerLease::try_active_writable(256).unwrap();
    binary_owner
        .append_active_writable(&bytes, 520, None)
        .unwrap();
    let snapshot = binary_owner.clone_pinned_exact().unwrap();
    assert!(!binary_owner.active_writable_is_uniquely_owned());
    let descriptor =
        ResidentBinaryLeaseDescriptor::from_seeded_active_writable(binary_owner).unwrap();
    let mut young = FreshDirectInput::empty();
    let active_index = append_direct_object(
        &mut young,
        active_writable_binary_words(
            ObjectKind::Binary,
            0,
            520,
            descriptor.writable_epoch,
            1,
            DescriptorSlotGeneration::INITIAL,
        ),
    );
    let leased_index = append_direct_object(
        &mut young,
        leased_binary_words(
            ObjectKind::Binary,
            0,
            520,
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
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 1,
        },
    )
    .expect("the shared writable fixture has one coherent lease and two read windows");
    let active = owner
        .direct_execution_word_for_test(DirectSpace::Young, active_index, DirectKind::Boxed)
        .unwrap();
    let leased = owner
        .direct_execution_word_for_test(DirectSpace::Young, leased_index, DirectKind::Boxed)
        .unwrap();
    let grown = owner
        .grow_stopped(
            Box::new([active, leased]),
            B5Growth {
                young_capacity: 64,
                old_capacity: 0,
                cold_capacity: 1,
            },
        )
        .unwrap_or_else(|failure| {
            panic!("reserve the writable alias tail: {:?}", failure.rejection)
        });
    let mut owner = grown.owner;
    let roots = grown.roots;
    let before = owner.root_scan_identity(&domain.lease).unwrap();
    assert!(active_writable_state(&owner, roots[0]).3);

    arm_active_writable_allocation_fault();
    let failed = owner
        .try_install_nonmoving_active_writable_append(
            &domain.lease,
            Box::new([roots[0]]),
            0,
            OwnedBitstringBytes::try_from_vec(vec![0x5a], 8).unwrap(),
            RegionSetWritableAppendMode::Private,
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 256 / BEAM_WORD_BYTES,
                old_binary_words: 0,
            },
        )
        .err()
        .expect("the shared current source reaches the armed COW allocation fault");
    assert_eq!(failed.existing_roots.as_ref(), &[roots[0]]);
    assert_eq!(failed.tail.bytes, vec![0x5a]);
    assert_eq!(failed.tail.bit_len, 8);
    assert_eq!(
        failed.rejection,
        RegionSetWritableAppendRejection::Build(RegionSetTermBuildRejection::Allocation)
    );
    assert!(before.same_publication(&owner.root_scan_identity(&domain.lease).unwrap()));
    assert_eq!(active_writable_state(&owner, roots[0]).0, Some(1));
    assert_eq!(active_writable_state(&owner, roots[0]).1, 1);
    assert_eq!(snapshot.accessible_bit_len(), Some(520));
    assert_eq!(snapshot.accessible_bytes(), bytes.as_slice());

    let commit = owner
        .try_install_nonmoving_active_writable_append(
            &domain.lease,
            Box::new([roots[0]]),
            0,
            OwnedBitstringBytes::try_from_vec(vec![0x5a], 8).unwrap(),
            RegionSetWritableAppendMode::Private,
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 256 / BEAM_WORD_BYTES,
                old_binary_words: 0,
            },
        )
        .unwrap()
        .unwrap_or_else(|_| panic!("the qualified shared source fits its reserved tail"));
    assert!(commit.rewritten_existing_roots.is_none());
    assert!(before.same_publication(&owner.root_scan_identity(&domain.lease).unwrap()));
    assert_eq!(commit.copied_bits, 520);
    assert_eq!(commit.replacement_young_binary_words, 256 / BEAM_WORD_BYTES);
    assert_eq!(commit.replacement_old_binary_words, 0);
    assert!(!commit.retirement_incident);
    assert_eq!(snapshot.accessible_bit_len(), Some(520));
    assert_eq!(snapshot.accessible_bytes(), bytes.as_slice());
    for &root in roots.iter() {
        assert_eq!(
            owner
                .with_owner_term_ref(root, |binary| binary.as_binary_bytes().unwrap())
                .unwrap(),
            Some(bytes.clone()),
            "old direct aliases keep their original bytes and extents"
        );
    }
    let mut expected = bytes.clone();
    expected.push(0x5a);
    assert_eq!(
        active_writable_state(&owner, roots[0]),
        (Some(1), 2, true, false, 256, expected.clone())
    );
    assert_eq!(
        active_writable_state(&owner, commit.exported_root),
        (Some(2), 2, true, true, 256, expected)
    );
    owner.close();
}

#[test]
fn active_writable_phase_one_keeps_suffix_unpublished_until_exact_finish() {
    let domain = Domain::new();
    let bytes = vec![0xa5; 65];
    let (mut owner, active, leased) = active_writable_fixture(&domain, 256, &bytes, 520);
    let commit = owner
        .install_active_writable_append(
            &domain.lease,
            Box::new([active, leased]),
            0,
            OwnedBitstringBytes::try_from_vec(vec![0], 8).unwrap(),
            RegionSetWritableAppendMode::Private,
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 256 / BEAM_WORD_BYTES,
                old_binary_words: 0,
            },
        )
        .unwrap();
    let rewritten = commit
        .rewritten_existing_roots
        .as_ref()
        .expect("phase one relocates the complete roots");
    assert_eq!(
        owner
            .with_owner_term_ref(commit.exported_root, |binary| {
                binary.as_binary_bytes().unwrap()
            })
            .unwrap()
            .unwrap()
            .last(),
        Some(&0),
        "phase one publishes no caller tail byte"
    );
    assert_eq!(
        owner.finish_active_writable_tail(
            rewritten[0],
            520,
            OwnedBitstringBytes::try_from_vec(vec![0x5a], 8).unwrap(),
        ),
        Err(RegionSetWritableTailFinishRejection::InvalidWriter),
        "a relocated source alias cannot finish the new writer"
    );
    owner
        .finish_active_writable_tail(
            commit.exported_root,
            520,
            OwnedBitstringBytes::try_from_vec(vec![0x5a], 8).unwrap(),
        )
        .unwrap();
    let mut expected = bytes;
    expected.push(0x5a);
    assert_eq!(
        owner
            .with_owner_term_ref(commit.exported_root, |binary| {
                binary.as_binary_bytes().unwrap()
            })
            .unwrap(),
        Some(expected)
    );
    owner.close();
}

#[test]
fn active_writable_stale_and_pinned_fallbacks_copy_without_source_mutation() {
    let domain = Domain::new();
    let bytes = (0_u8..65).collect::<Vec<_>>();

    let (mut pinned_owner, pinned, pinned_alias) =
        active_writable_fixture(&domain, 256, &bytes, 520);
    assert!(
        pinned_owner
            .pin_writable_binary_for_match_context(pinned_alias)
            .unwrap()
    );
    let private = pinned_owner
        .install_active_writable_append(
            &domain.lease,
            Box::new([pinned, pinned_alias]),
            0,
            OwnedBitstringBytes::try_from_vec(vec![0xa0], 3).unwrap(),
            RegionSetWritableAppendMode::Private,
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 65 / BEAM_WORD_BYTES,
                old_binary_words: 0,
            },
        )
        .unwrap();
    assert_eq!(private.copied_bits, 520);
    assert_eq!(
        private.replacement_young_binary_words,
        65 / BEAM_WORD_BYTES + 132 / BEAM_WORD_BYTES
    );
    let private_roots = private.rewritten_existing_roots.unwrap();
    assert_eq!(
        active_writable_state(&pinned_owner, private_roots[0]),
        (Some(1), 1, false, false, 65, bytes.clone()),
        "private fallback never reactivates or mutates the pinned source"
    );
    let mut private_bytes = bytes.clone();
    private_bytes.push(0xa0);
    assert_eq!(
        active_writable_state(&pinned_owner, private.exported_root),
        (Some(1), 1, true, true, 132, private_bytes)
    );
    pinned_owner.close();

    let (mut stale_owner, active, leased) = active_writable_fixture(&domain, 256, &bytes, 520);
    let first = stale_owner
        .install_active_writable_append(
            &domain.lease,
            Box::new([active, leased]),
            0,
            OwnedBitstringBytes::try_from_vec(vec![0x5a], 8).unwrap(),
            RegionSetWritableAppendMode::Private,
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 256 / BEAM_WORD_BYTES,
                old_binary_words: 0,
            },
        )
        .unwrap();
    let first_roots = first.rewritten_existing_roots.unwrap();
    let stale = first_roots[0];
    let leased = first_roots[1];
    let current = first.exported_root;
    let checked = stale_owner
        .install_active_writable_append(
            &domain.lease,
            Box::new([stale, leased, current]),
            0,
            OwnedBitstringBytes::try_from_vec(vec![0x80], 1).unwrap(),
            RegionSetWritableAppendMode::Checked,
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 256 / BEAM_WORD_BYTES,
                old_binary_words: 0,
            },
        )
        .unwrap();
    assert_eq!(checked.copied_bits, 520);
    assert_eq!(
        checked.replacement_young_binary_words,
        2 * (256 / BEAM_WORD_BYTES)
    );
    let checked_roots = checked.rewritten_existing_roots.unwrap();
    let mut current_bytes = bytes.clone();
    current_bytes.push(0x5a);
    assert_eq!(
        active_writable_state(&stale_owner, checked_roots[0]),
        (Some(1), 2, true, false, 256, current_bytes.clone()),
        "copying a stale window does not change its shared current descriptor"
    );
    assert_eq!(
        active_writable_state(&stale_owner, checked_roots[2]),
        (Some(2), 2, true, true, 256, current_bytes),
        "the existing current writer remains current after stale fallback"
    );
    let mut checked_bytes = bytes;
    checked_bytes.push(0x80);
    assert_eq!(
        active_writable_state(&stale_owner, checked.exported_root),
        (Some(1), 1, true, true, 256, checked_bytes)
    );
    stale_owner.close();
}

#[test]
fn active_writable_seeded_append_uses_vacant_tail_and_preserves_roots() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let initial = LiveB5Source::open(&owner).unwrap().descriptor;
    let grown = owner
        .grow_stopped_inner(
            Some(&domain.lease),
            Box::new([]),
            B5Growth {
                young_capacity: initial.young_capacity + 16,
                old_capacity: initial.old_capacity,
                cold_capacity: initial.cold_capacity + 4,
            },
            RelocationFaultSelector::default(),
        )
        .unwrap_or_else(|failure| panic!("seeded append reserve: {:?}", failure.rejection));
    owner = grown.owner;

    let source_bytes = vec![0x12, 0x34, 0x56, 0x78, 0x9a];
    let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let source = builder.binary(OwnedBinaryBytes::from_vec(source_bytes.clone()))?;
        builder.select_result(source)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_atom| -> Result<AtomIndex, core::convert::Infallible> {
            unreachable!("the inline source contains no atoms")
        },
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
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
    let compound_plan = PreparedTermBuildPlan::build(1, |builder, roots| {
        let source = builder.existing(roots.get(0).unwrap())?;
        let small = builder.small(37)?;
        let compound = builder.tuple(&[source, small])?;
        builder.select_result(compound)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_atom| -> Result<AtomIndex, core::convert::Infallible> {
            unreachable!("the compound root contains no atoms")
        },
        TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([0])).unwrap(),
    )
    .unwrap();
    let compound = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([source]),
            RegionSetFragmentInstallVHeapBase::default(),
            compound_plan,
        )
        .unwrap();
    let source = compound
        .rewritten_existing_roots
        .map_or(source, |rewritten| rewritten[0]);
    let other_root = compound.exported_root;
    let roots = Box::new([source, other_root]);
    let owner_identity = owner.owner_identity().unwrap();

    let commit = owner
        .install_active_writable_append(
            &domain.lease,
            roots,
            0,
            OwnedBitstringBytes::try_from_vec(vec![0xa0], 3).unwrap(),
            RegionSetWritableAppendMode::Checked,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();

    assert!(commit.rewritten_existing_roots.is_none());
    assert_eq!(owner.owner_identity().unwrap(), owner_identity);
    assert_eq!(commit.copied_bits, 40);
    assert_eq!(commit.replacement_young_binary_words, 256 / BEAM_WORD_BYTES);
    assert_eq!(commit.replacement_old_binary_words, 0);
    assert_eq!(
        built_bitstring_snapshot(&owner, source),
        (ObjectKind::Binary, 40, source_bytes.clone(), false),
        "the original inline root stays at its original word and bytes"
    );
    owner
        .with_owner_term_ref(other_root, |tuple| {
            assert_eq!(tuple.tuple_arity().unwrap(), Some(2));
            tuple
                .with_tuple_element(0, |child| assert_eq!(child.word, source))
                .unwrap()
                .unwrap();
            tuple
                .with_tuple_element(1, |child| assert_eq!(child.as_small(), Some(37)))
                .unwrap()
                .unwrap();
        })
        .unwrap();
    let mut result_bytes = source_bytes;
    result_bytes.push(0xa0);
    assert_eq!(
        built_bitstring_snapshot(&owner, commit.exported_root),
        (ObjectKind::BitBinary, 43, result_bytes, true),
        "the fresh active result is published into the existing vacant tail"
    );
    owner.close();
}

#[test]
fn active_writable_inline_nonword_fallback_is_fallible_and_source_conserving() {
    let domain = Domain::new();
    let source_bytes = vec![1, 2, 3, 4, 5];
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let source = builder.binary(OwnedBinaryBytes::from_vec(source_bytes.clone()))?;
        builder.select_result(source)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_atom| -> Result<AtomIndex, core::convert::Infallible> {
            unreachable!("the inline source contains no atoms")
        },
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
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
    assert_eq!(
        built_binary_snapshot(&owner, source),
        (source_bytes.clone(), false)
    );

    arm_active_writable_allocation_fault();
    let roots = Box::new([source]);
    let failure = owner
        .install_active_writable_append(
            &domain.lease,
            roots.clone(),
            0,
            OwnedBitstringBytes::try_from_vec(vec![0xa0], 3).unwrap(),
            RegionSetWritableAppendMode::Checked,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap_err();
    assert_eq!(failure.existing_roots.as_ref(), roots.as_ref());
    assert_eq!(failure.tail.bytes, vec![0xa0]);
    assert_eq!(failure.tail.bit_len, 3);
    assert_eq!(
        failure.rejection,
        RegionSetWritableAppendRejection::Build(RegionSetTermBuildRejection::Allocation)
    );
    assert_eq!(
        built_binary_snapshot(&owner, source),
        (source_bytes.clone(), false)
    );

    let success = owner
        .install_active_writable_append(
            &domain.lease,
            roots,
            0,
            OwnedBitstringBytes::try_from_vec(vec![0xa0], 3).unwrap(),
            RegionSetWritableAppendMode::Checked,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    assert_eq!(success.copied_bits, 40);
    assert_eq!(
        success.replacement_young_binary_words,
        256 / BEAM_WORD_BYTES
    );
    let rewritten = success.rewritten_existing_roots.unwrap();
    assert_eq!(
        built_binary_snapshot(&owner, rewritten[0]),
        (source_bytes.clone(), false)
    );
    let mut result_bytes = source_bytes;
    result_bytes.push(0xa0);
    assert_eq!(
        active_writable_state(&owner, success.exported_root),
        (Some(1), 1, true, true, 256, result_bytes)
    );
    owner.close();
}

#[test]
fn active_writable_stopped_collection_preserves_epoch_or_restores_exact_source() {
    let domain = Domain::new();
    let bytes = (0_u8..65).collect::<Vec<_>>();

    for fault in [
        RelocationFaultPoint::BeforeAllocation,
        RelocationFaultPoint::AfterDescriptorRecord(1),
        RelocationFaultPoint::BeforeSwap,
    ] {
        let (owner, active, leased) = active_writable_fixture(&domain, 256, &bytes, 520);
        let roots = Box::new([active, leased]);
        let failure = match owner.collect_stopped_with_fault(roots.clone(), fault) {
            Err(failure) => failure,
            Ok(_) => panic!("collection fault {fault:?} must reject before publication"),
        };
        assert_eq!(failure.roots.as_ref(), roots.as_ref());
        assert_eq!(
            active_writable_state(&failure.owner, active),
            (Some(1), 1, true, true, 256, bytes.clone()),
            "collection fault {fault:?} restores the exact active source"
        );
        failure.owner.close();
    }

    let (owner, active, leased) = active_writable_fixture(&domain, 256, &bytes, 520);
    let success = match owner.collect_stopped(Box::new([active, leased])) {
        Ok(success) => success,
        Err(failure) => panic!(
            "canonical active roots must survive stopped collection: {:?}",
            failure.rejection
        ),
    };
    assert_eq!(success.report.reachable_descriptors, 1);
    assert_eq!(success.report.reachable_young_objects, 2);
    assert_eq!(
        active_writable_state(&success.owner, success.roots[0]),
        (Some(1), 1, true, true, 256, bytes.clone())
    );
    assert_eq!(
        success
            .owner
            .with_owner_term_ref(success.roots[1], |binary| {
                binary.as_binary_bytes().unwrap()
            })
            .unwrap(),
        Some(bytes)
    );
    success.owner.close();
}

#[test]
fn shared_binary_window_keeps_large_backing_and_copies_inline_head() {
    let domain = Domain::new();
    let source = (0..4096)
        .map(|index| (index % 251) as u8)
        .collect::<Vec<_>>();
    let backing = Arc::<[u8]>::from(source.clone());
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, move |builder, _roots| {
        let window = builder.shared_binary_window(backing, 100, 1000)?;
        builder.select_result(window)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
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
    owner
        .with_owner_term_ref(commit.exported_root, |binary| {
            assert_eq!(
                binary.as_binary_bytes().unwrap(),
                Some(source[100..1100].to_vec())
            );
            assert_eq!(binary.bitstring_referenced_byte_size().unwrap(), Some(4096));
        })
        .unwrap();
    owner.close();

    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let backing = Arc::<[u8]>::from(vec![7; 100]);
    let plan = PreparedTermBuildPlan::build(0, move |builder, _roots| {
        let window = builder.shared_binary_window(backing, 8, 4)?;
        builder.select_result(window)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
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
    owner
        .with_owner_term_ref(commit.exported_root, |binary| {
            assert_eq!(binary.as_binary_bytes().unwrap(), Some(vec![7; 4]));
            assert_eq!(binary.bitstring_referenced_byte_size().unwrap(), Some(4));
        })
        .unwrap();
    owner.close();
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

#[test]
fn operand_local_loader_key_order_separates_root_atoms_from_exact_descendants() {
    let domain = Domain::new();
    let later_name = Atom::from_utf8(b"zz_loader_workspace_root_atom").expect("valid test atom");
    let earlier_name = Atom::from_utf8(b"aa_loader_workspace_root_atom").expect("valid test atom");
    let later = atom_registry::intern_atom(&later_name);
    let earlier = atom_registry::intern_atom(&earlier_name);
    assert!(later.index() < earlier.index());
    assert!(later.atom().as_str() > earlier.atom().as_str());

    let literals = [
        EtfTerm::Atom(later_name.clone()),
        EtfTerm::Atom(earlier_name.clone()),
        EtfTerm::Tuple(vec![EtfTerm::Atom(later_name.clone())]),
        EtfTerm::Tuple(vec![EtfTerm::Atom(earlier_name.clone())]),
        EtfTerm::List {
            elements: vec![EtfTerm::Atom(later_name)],
            tail: Box::new(EtfTerm::Nil),
        },
        EtfTerm::List {
            elements: vec![EtfTerm::Atom(earlier_name)],
            tail: Box::new(EtfTerm::Nil),
        },
    ];
    let inputs = literals
        .iter()
        .map(ModuleLiteralInput::etf)
        .collect::<Vec<_>>();
    let cohort = domain
        .lease
        .activate_module_literal_image(&inputs, module_literal_activation_identity(), |atom| {
            Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom))
        })
        .unwrap();
    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    assert_eq!(
        finish_activated_order(
            &owner,
            &cohort,
            0,
            1,
            PreparedLexicalSemanticPurpose::LoaderMapKeyOrder,
            1,
        ),
        (core::cmp::Ordering::Less, 0),
        "only the root Atom pair follows registry order"
    );
    assert_eq!(
        finish_activated_order(
            &owner,
            &cohort,
            2,
            3,
            PreparedLexicalSemanticPurpose::LoaderMapKeyOrder,
            1,
        )
        .0,
        core::cmp::Ordering::Greater,
        "tuple descendants use exact atom-name order"
    );
    assert_eq!(
        finish_activated_order(
            &owner,
            &cohort,
            4,
            5,
            PreparedLexicalSemanticPurpose::LoaderMapKeyOrder,
            1,
        )
        .0,
        core::cmp::Ordering::Greater,
        "list descendants use exact atom-name order"
    );
    owner.close();
}

#[test]
fn operand_local_loader_key_order_uses_nested_flat_virtual_schedule() {
    let domain = Domain::new();
    let z_name = Atom::from_utf8(b"zz_loader_workspace_nested_atom").expect("valid test atom");
    let a_name = Atom::from_utf8(b"aa_loader_workspace_nested_atom").expect("valid test atom");
    let z = atom_registry::intern_atom(&z_name);
    let a = atom_registry::intern_atom(&a_name);
    assert!(z.index() < a.index());
    assert!(z.atom().as_str() > a.atom().as_str());

    let left = EtfTerm::Map(vec![
        (EtfTerm::Atom(a_name.clone()), EtfTerm::SmallInteger(1)),
        (EtfTerm::Atom(z_name.clone()), EtfTerm::SmallInteger(9)),
    ]);
    let right = EtfTerm::Map(vec![
        (EtfTerm::Atom(a_name), EtfTerm::SmallInteger(2)),
        (EtfTerm::Atom(z_name), EtfTerm::SmallInteger(1)),
    ]);
    let cohort = domain
        .lease
        .activate_module_literal_image(
            &[
                ModuleLiteralInput::etf(&left),
                ModuleLiteralInput::etf(&right),
            ],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let (loader_order, pending) = finish_activated_order(
        &owner,
        &cohort,
        0,
        1,
        PreparedLexicalSemanticPurpose::LoaderMapKeyOrder,
        1,
    );
    assert_eq!(
        loader_order,
        core::cmp::Ordering::Greater,
        "the registry-first Z value decides before the name-first A value"
    );
    assert!(pending > 1, "the nested comparison must resume in place");
    owner.close();
}

#[test]
fn operand_local_exact_equality_is_one_pass_bounded_and_revalidates_receipts() {
    const ARITY: usize = 257;

    let domain = Domain::new();
    let literal = EtfTerm::Tuple(vec![EtfTerm::Nil; ARITY]);
    let cohort = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&literal)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let input = FreshB5Input {
        young: direct_input(ARITY + 1, DirectStartShape::Boxed),
        old: FreshDirectInput::empty(),
        resident_descriptors: Box::new([]),
        hamt_descriptors: Box::new([]),
        descriptor_capacity: 0,
    };
    let mut owner = RegionSetOwner::build(&domain.lease, input).unwrap();
    let resident = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let mut workspace = PreparedLexicalSemanticWorkspace::new();

    workspace.try_reserve_pair_capacity(1, 0).unwrap();
    let mut charged = 0usize;
    let mut capacity_yields = 0usize;
    loop {
        match resume_activated_equality(
            &owner,
            &mut workspace,
            resident,
            &cohort,
            PreparedLexicalSemanticPurpose::ExactEquality,
            1,
        )
        .unwrap()
        {
            PreparedLexicalSemanticWorkspaceProgress::Pending { work_charged } => {
                assert_eq!(work_charged, 1);
                charged += work_charged;
            }
            PreparedLexicalSemanticWorkspaceProgress::NeedCapacity {
                work_charged,
                required_tasks: _,
                required_seen: _,
            } => {
                assert!(work_charged <= 1);
                charged += work_charged;
                capacity_yields += 1;
                let tasks = workspace.pair_tasks.clone();
                let seen = workspace.pair_seen.clone();
                workspace.try_reserve_pending_pair_capacity().unwrap();
                assert_eq!(workspace.pair_tasks, tasks);
                assert_eq!(workspace.pair_seen, seen);
            }
            PreparedLexicalSemanticWorkspaceProgress::Ready {
                work_charged,
                result,
            } => {
                charged += work_charged;
                assert_eq!(result, PreparedLexicalSemanticResult::Equality(true));
                break;
            }
        }
    }
    assert!(capacity_yields > 0);
    assert!(charged <= ARITY * 2 + 6, "one pass charged {charged}");

    let unlike = EtfTerm::List {
        elements: vec![EtfTerm::Nil],
        tail: Box::new(EtfTerm::Nil),
    };
    let unlike_cohort = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&unlike)],
            crate::ModuleLiteralActivationIdentity::new(
                NonZeroU64::new(1).unwrap(),
                NonZeroU64::new(2).unwrap(),
            ),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let pair_input = FreshB5Input {
        young: direct_input(3, DirectStartShape::Boxed),
        old: FreshDirectInput::empty(),
        resident_descriptors: Box::new([]),
        hamt_descriptors: Box::new([]),
        descriptor_capacity: 0,
    };
    let pair_owner = RegionSetOwner::build(&domain.lease, pair_input).unwrap();
    let pair_word = pair_owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    workspace.try_reserve_pair_capacity(1, 0).unwrap();
    assert_eq!(
        resume_activated_equality(
            &pair_owner,
            &mut workspace,
            pair_word,
            &unlike_cohort,
            PreparedLexicalSemanticPurpose::ExactEquality,
            1,
        )
        .unwrap(),
        PreparedLexicalSemanticWorkspaceProgress::Ready {
            work_charged: 1,
            result: PreparedLexicalSemanticResult::Equality(false),
        }
    );

    workspace.try_reserve_pair_capacity(1, 0).unwrap();
    assert!(matches!(
        resume_activated_equality(
            &owner,
            &mut workspace,
            resident,
            &cohort,
            PreparedLexicalSemanticPurpose::ExactEquality,
            1,
        )
        .unwrap(),
        PreparedLexicalSemanticWorkspaceProgress::Pending { work_charged: 1 }
    ));
    owner.advance_scope_epoch_for_test(&domain.lease).unwrap();
    assert_eq!(
        resume_activated_equality(
            &owner,
            &mut workspace,
            resident,
            &cohort,
            PreparedLexicalSemanticPurpose::ExactEquality,
            1,
        ),
        Err(PreparedLexicalSemanticWorkspaceFailure {
            rejection: PreparedLexicalSemanticWorkspaceRejection::PublicationChanged,
            work_charged: 0,
        })
    );
    assert!(!workspace.is_active());
    owner.close();
    pair_owner.close();
}

#[test]
fn map_update_rooted_hash_rejects_role_switch_before_resuming_work() {
    let domain = Domain::new();
    let qualification = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&EtfTerm::Nil)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let capability = qualification.lexical_semantic_capability();
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(big_int(
                    ResidentBigIntSign::Positive,
                    &[0x0123_4567_89ab_cdef, 0xfedc_ba98_7654_3210, 7],
                )),
                Some(big_int(
                    ResidentBigIntSign::Positive,
                    &[0x1111_2222_3333_4444, 0x5555_6666_7777_8888, 9],
                )),
                Some(ResidentDescriptorInput::FlatMap(
                    ResidentFlatMapDescriptor::new(
                        1,
                        FlatMapPhysicalOrder::CanonicalAtBuild,
                        vec![
                            ExecutionWord::small(1).unwrap(),
                            ExecutionWord::small(10).unwrap(),
                        ]
                        .into_boxed_slice(),
                    )
                    .unwrap(),
                )),
                Some(ResidentDescriptorInput::FlatMap(
                    ResidentFlatMapDescriptor::new(
                        1,
                        FlatMapPhysicalOrder::CanonicalAtBuild,
                        vec![
                            ExecutionWord::small(2).unwrap(),
                            ExecutionWord::small(20).unwrap(),
                        ]
                        .into_boxed_slice(),
                    )
                    .unwrap(),
                )),
            ]
            .into_boxed_slice(),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 4,
        },
    )
    .unwrap();
    let roots = [
        external_word(1),
        external_word(2),
        external_word(3),
        external_word(4),
    ];
    let resident_roots = PreparedMapUpdateResidentRootSet::new(&roots, &[]);

    let mut scalar = PreparedMapUpdateCandidateSemanticWorkspace::new();
    assert!(matches!(
        owner
            .start_or_resume_map_update_rooted_hash(
                &domain.lease,
                41,
                0,
                resident_roots,
                &mut scalar,
                &capability,
                1,
            )
            .unwrap(),
        PreparedMapUpdateCandidateSemanticProgress::NeedHashCapacity {
            work_charged: 0,
            ..
        }
    ));
    scalar.try_reserve_pending_hash_capacity().unwrap();
    assert!(matches!(
        owner
            .start_or_resume_map_update_rooted_hash(
                &domain.lease,
                41,
                0,
                resident_roots,
                &mut scalar,
                &capability,
                1,
            )
            .unwrap(),
        PreparedMapUpdateCandidateSemanticProgress::Pending { work_charged: 1 }
    ));
    assert!(matches!(
        scalar.semantic.scalar_cursor,
        Some(PreparedLexicalSemanticScalarCursor::Hash { .. })
    ));
    assert!(matches!(
        owner.start_or_resume_map_update_rooted_hash(
            &domain.lease,
            41,
            1,
            resident_roots,
            &mut scalar,
            &capability,
            1,
        ),
        Err(PreparedMapUpdateCandidateSemanticFailure {
            rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                PreparedMapUpdateSemanticPlanRejection::RoleMismatch,
            ),
            work_charged: 0,
        })
    ));
    assert!(scalar.is_clear());

    let mut object = PreparedMapUpdateCandidateSemanticWorkspace::new();
    loop {
        let progress = owner
            .start_or_resume_map_update_rooted_hash(
                &domain.lease,
                42,
                2,
                resident_roots,
                &mut object,
                &capability,
                1,
            )
            .unwrap();
        match progress {
            PreparedMapUpdateCandidateSemanticProgress::Pending { work_charged: 1 } => {
                if matches!(
                    object.semantic.hash_tasks.last(),
                    Some(PreparedLexicalSemanticHashTask::Object { .. })
                ) {
                    break;
                }
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedHashCapacity {
                work_charged: 0,
                ..
            } => object.try_reserve_pending_hash_capacity().unwrap(),
            PreparedMapUpdateCandidateSemanticProgress::NeedResidentIdentityCapacity {
                work_charged: 0,
            } => object
                .try_reserve_pending_resident_identity_capacity()
                .unwrap(),
            other => panic!("rooted object hash returned {other:?}"),
        }
    }
    assert!(matches!(
        owner.start_or_resume_map_update_rooted_hash(
            &domain.lease,
            42,
            3,
            resident_roots,
            &mut object,
            &capability,
            1,
        ),
        Err(PreparedMapUpdateCandidateSemanticFailure {
            rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                PreparedMapUpdateSemanticPlanRejection::RoleMismatch,
            ),
            work_charged: 0,
        })
    ));
    assert!(object.is_clear());
    let immediate_words = [ExecutionWord::small(17).unwrap(), ExecutionWord::nil()];
    let immediate_roots = PreparedMapUpdateResidentRootSet::new(&immediate_words, &[]);
    for (role, word) in immediate_words.into_iter().enumerate() {
        let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
        assert!(
            owner
                .start_or_resume_map_update_rooted_hash(
                    &domain.lease,
                    43,
                    role,
                    immediate_roots,
                    &mut workspace,
                    &capability,
                    0,
                )
                .is_err()
        );
        assert!(workspace.is_clear());
        let expected = owner
            .with_owner_term_ref(word, |term| term.exact_hash().unwrap())
            .unwrap();
        assert!(matches!(owner.start_or_resume_map_update_rooted_hash(
                &domain.lease, 43, role, immediate_roots, &mut workspace, &capability, 1,
            ).unwrap(), PreparedMapUpdateCandidateSemanticProgress::ReadyHash {
                work_charged: 1, hash,
            } if hash == expected));
        assert!(workspace.semantic.is_clear());
        assert_eq!(workspace.semantic.hash_tasks.capacity(), 0);
        assert!(matches!(
            owner.start_or_resume_map_update_rooted_hash(
                &domain.lease,
                43,
                1 - role,
                immediate_roots,
                &mut workspace,
                &capability,
                1,
            ),
            Err(PreparedMapUpdateCandidateSemanticFailure {
                rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                    PreparedMapUpdateSemanticPlanRejection::RoleMismatch,
                ),
                work_charged: 0,
            })
        ));
        assert!(workspace.is_clear());
    }
    owner.close();
}

#[test]
fn map_update_flat_key_order_uses_resident_atom_indices_and_nested_flat_schedule() {
    let domain = Domain::new();
    let qualification = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&EtfTerm::Nil)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let capability = qualification.lexical_semantic_capability();
    let z_name = Atom::from_utf8(b"zz_map_update_flat_key_order").unwrap();
    let a_name = Atom::from_utf8(b"aa_map_update_flat_key_order").unwrap();
    let z = atom_registry::intern_atom(&z_name);
    let a = atom_registry::intern_atom(&a_name);
    assert!(z.index() < a.index());
    assert!(z.atom().as_str() > a.atom().as_str());
    let z_word = ExecutionWord::atom(z.index()).unwrap();
    let a_word = ExecutionWord::atom(a.index()).unwrap();

    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(ResidentDescriptorInput::FlatMap(
                    ResidentFlatMapDescriptor::new(
                        2,
                        FlatMapPhysicalOrder::CanonicalAtBuild,
                        vec![
                            z_word,
                            ExecutionWord::small(9).unwrap(),
                            a_word,
                            ExecutionWord::small(1).unwrap(),
                        ]
                        .into_boxed_slice(),
                    )
                    .unwrap(),
                )),
                Some(ResidentDescriptorInput::FlatMap(
                    ResidentFlatMapDescriptor::new(
                        2,
                        FlatMapPhysicalOrder::CanonicalAtBuild,
                        vec![
                            z_word,
                            ExecutionWord::small(1).unwrap(),
                            a_word,
                            ExecutionWord::small(2).unwrap(),
                        ]
                        .into_boxed_slice(),
                    )
                    .unwrap(),
                )),
            ]
            .into_boxed_slice(),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 2,
        },
    )
    .unwrap();

    assert_eq!(
        owner
            .map_update_source_kind(&domain.lease, external_word(2))
            .unwrap(),
        PreparedMapUpdateSourceKind::Flat,
    );

    let finish = |workspace: &mut PreparedMapUpdateCandidateSemanticWorkspace,
                  roots: &[ExecutionWord],
                  left_role: usize,
                  right_role: usize| {
        loop {
            match owner
                .start_or_resume_map_update_semantic_pair(
                    &domain.lease,
                    51,
                    workspace,
                    PreparedMapUpdateResidentRootSet::new(roots, &[]),
                    &capability,
                    PreparedLexicalSemanticPurpose::FlatMapKeyOrder,
                    PreparedLexicalSemanticOperandRef::Resident(roots[left_role]),
                    Some(left_role),
                    None,
                    PreparedLexicalSemanticOperandRef::Resident(roots[right_role]),
                    Some(right_role),
                    None,
                    1,
                )
                .unwrap()
            {
                PreparedMapUpdateCandidateSemanticProgress::Pending { work_charged: 1 } => {}
                PreparedMapUpdateCandidateSemanticProgress::NeedPairCapacity {
                    work_charged: 0,
                    ..
                } => workspace.try_reserve_pending_pair_capacity().unwrap(),
                PreparedMapUpdateCandidateSemanticProgress::NeedResidentIdentityCapacity {
                    work_charged: 0,
                } => workspace
                    .try_reserve_pending_resident_identity_capacity()
                    .unwrap(),
                PreparedMapUpdateCandidateSemanticProgress::ReadyOrder {
                    work_charged: 1,
                    order,
                } => break order,
                other => panic!("resident Flat key order returned {other:?}"),
            }
        }
    };

    let immediate_roots = [z_word, a_word];
    let mut immediate = PreparedMapUpdateCandidateSemanticWorkspace::new();
    immediate.semantic.try_reserve_pair_capacity(1, 0).unwrap();
    assert_eq!(
        finish(&mut immediate, &immediate_roots, 0, 1),
        core::cmp::Ordering::Less,
        "direct resident atoms follow runtime registry order"
    );
    assert!(immediate.is_clear());

    let flat_roots = [external_word(1), external_word(2)];
    let mut nested = PreparedMapUpdateCandidateSemanticWorkspace::new();
    nested.semantic.try_reserve_pair_capacity(1, 0).unwrap();
    assert_eq!(
        finish(&mut nested, &flat_roots, 0, 1),
        core::cmp::Ordering::Greater,
        "nested resident Flat maps compare values in their stored loader-key order"
    );
    let long_prefix = "tuple_order_shared_prefix_".repeat(6);
    let long_left = Atom::from_utf8(format!("{long_prefix}a").as_bytes()).unwrap();
    let long_right = Atom::from_utf8(format!("{long_prefix}z").as_bytes()).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let one = builder.small(1)?;
        let two = builder.small(2)?;
        let nine = builder.small(9)?;
        let zero = builder.small(0)?;
        let nil = builder.nil()?;
        let a = builder.atom(a_name.clone())?;
        let z = builder.atom(z_name.clone())?;
        let long_a = builder.atom(long_left.clone())?;
        let long_z = builder.atom(long_right.clone())?;
        let arity_left = builder.tuple(&[nine])?;
        let arity_right = builder.tuple(&[zero, zero])?;
        let fields_left = builder.tuple(&[one, a, nil])?;
        let fields_right = builder.tuple(&[one, z, nil])?;
        let fields_equal = builder.tuple(&[one, a, nil])?;
        let long_left = builder.tuple(&[long_a])?;
        let long_right = builder.tuple(&[long_z])?;
        let child_left = builder.tuple(&[one])?;
        let child_right = builder.tuple(&[two])?;
        let nested_left = builder.tuple(&[child_left])?;
        let nested_right = builder.tuple(&[child_right])?;
        let float_left = builder.float(1.5)?;
        let float_right = builder.float(2.5)?;
        let float_tuple_left = builder.tuple(&[float_left])?;
        let float_tuple_right = builder.tuple(&[float_right])?;
        let stored_map = builder.canonical_map(
            &[(fields_right, one)],
            CanonicalMapBuildBudget::new(1, 1, 100_000, MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES),
        )?;
        let output = builder.tuple(&[
            arity_left,
            arity_right,
            fields_left,
            fields_right,
            long_left,
            long_right,
            nested_left,
            nested_right,
            fields_equal,
            stored_map,
            float_tuple_left,
            float_tuple_right,
        ])?;
        builder.select_result(output)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let mut tuple_owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let commit = tuple_owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap();
    let tuple_roots = tuple_owner
        .with_term_ref(&domain.lease, commit.exported_root, |term| {
            (0..12)
                .map(|index| term.tuple_element_word(index).unwrap().unwrap())
                .collect::<Vec<_>>()
        })
        .unwrap();
    for budget in [64, 1, 8] {
        for (left, right, expected, compound) in [
            (0, 1, core::cmp::Ordering::Less, false),
            (2, 3, core::cmp::Ordering::Less, false),
            (2, 8, core::cmp::Ordering::Equal, false),
            (4, 5, core::cmp::Ordering::Less, false),
            (6, 7, core::cmp::Ordering::Less, true),
        ] {
            if budget == 8 && left != 4 {
                continue;
            }
            let mut roots = tuple_roots.clone();
            let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
            let result = try_finish_map_update_semantic_pair_for_test(
                &tuple_owner,
                &domain.lease,
                &capability,
                52,
                &mut workspace,
                &mut roots,
                PreparedLexicalSemanticPurpose::FlatMapKeyOrder,
                left,
                right,
                None,
                budget,
            )
            .unwrap();
            assert_eq!(result, PreparedLexicalSemanticResult::Ordering(expected));
            if compound {
                assert!(
                    roots.len() > tuple_roots.len(),
                    "retained traversal admits tuple descendants: budget={budget}, pair=({left},{right})"
                );
            } else {
                assert_eq!(
                    roots.len(),
                    tuple_roots.len(),
                    "immediate tuple fields keep roots local"
                );
            }
        }
    }
    // The same scoped tuple discharge serves arithmetic comparison.
    // Unsupported nested objects and floats still enter the original
    // rooted traversal. Floats remain scoped scalars there; nested
    // objects require their exact descendant roots.
    for budget in [64, 1, 8] {
        for (left, right, expected, compound) in [
            (0, 1, core::cmp::Ordering::Less, false),
            (2, 3, core::cmp::Ordering::Less, false),
            (2, 8, core::cmp::Ordering::Equal, false),
            (4, 5, core::cmp::Ordering::Less, false),
            (6, 7, core::cmp::Ordering::Less, true),
            (10, 11, core::cmp::Ordering::Less, false),
        ] {
            let mut roots = tuple_roots.clone();
            let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
            let result = try_finish_map_update_semantic_pair_for_test(
                &tuple_owner,
                &domain.lease,
                &capability,
                55,
                &mut workspace,
                &mut roots,
                PreparedLexicalSemanticPurpose::ArithmeticOrder,
                left,
                right,
                None,
                budget,
            )
            .unwrap();
            assert_eq!(result, PreparedLexicalSemanticResult::Ordering(expected));
            assert!(workspace.semantic.is_clear());
            // The enclosing caller owns publication and identity caches.
            workspace.clear();
            assert!(workspace.is_clear());
            if compound {
                assert!(
                    roots.len() > tuple_roots.len(),
                    "arithmetic fallback retains exact descendant roots: budget={budget}, pair=({left},{right})"
                );
            } else {
                assert_eq!(
                    roots.len(),
                    tuple_roots.len(),
                    "arithmetic scalar fields stay inside the original loan"
                );
            }
        }
    }
    let mut direct = PreparedMapUpdateCandidateSemanticWorkspace::new();
    match tuple_owner
        .prepare_map_update_flat_key_order(
            &domain.lease,
            53,
            9,
            0,
            2,
            PreparedMapUpdateResidentRootSet::new(&tuple_roots, &[]),
            &capability,
            &mut direct,
            64,
        )
        .unwrap()
    {
        PreparedMapUpdateCandidateSemanticProgress::ReadyOrder {
            order,
            work_charged,
        } => {
            assert_eq!(order, core::cmp::Ordering::Less);
            assert!(work_charged <= 64);
        }
        other => panic!("fitting scoped candidate order returned {other:?}"),
    }
    assert!(direct.is_clear());
    assert_eq!(tuple_roots.len(), 12);

    let mut fallback = PreparedMapUpdateCandidateSemanticWorkspace::new();
    let need = match tuple_owner
        .prepare_map_update_flat_key_order(
            &domain.lease,
            53,
            9,
            0,
            2,
            PreparedMapUpdateResidentRootSet::new(&tuple_roots, &[]),
            &capability,
            &mut fallback,
            1,
        )
        .unwrap()
    {
        PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRoot {
            need,
            work_charged,
        } => {
            assert!(work_charged <= 1);
            need
        }
        other => panic!("small scoped candidate budget returned {other:?}"),
    };
    assert_eq!(need.source_role(), 9);
    assert!(matches!(
        need.locus,
        PreparedMapUpdateResidentSemanticRootLocus::FlatEntry {
            parent_role: 9,
            pair: 0,
            pair_count: 1,
        }
    ));
    let rejection = tuple_owner
        .prepare_map_update_flat_key_order(
            &domain.lease,
            53,
            9,
            0,
            2,
            PreparedMapUpdateResidentRootSet::new(&tuple_roots, &[]),
            &capability,
            &mut fallback,
            64,
        )
        .unwrap_err();
    assert!(matches!(
        rejection.rejection,
        PreparedMapUpdateCandidateSemanticRejection::Plan(
            PreparedMapUpdateSemanticPlanRejection::Candidate
        )
    ));
    assert!(fallback.expects_resident_semantic_root(&need));
    let mut candidate = ExecutionWord::nil();
    tuple_owner
        .fulfill_lexical_map_update_resident_semantic_root(
            &domain.lease,
            &capability,
            tuple_roots[9],
            53,
            9,
            &need,
            &mut candidate,
        )
        .unwrap();
    let mut roots = tuple_roots.clone();
    let candidate_role = roots.len();
    roots.push(candidate);
    fallback.accept_flat_point_candidate_root(&need).unwrap();
    assert_eq!(
        try_finish_map_update_semantic_pair_for_test(
            &tuple_owner,
            &domain.lease,
            &capability,
            53,
            &mut fallback,
            &mut roots,
            PreparedLexicalSemanticPurpose::FlatMapKeyOrder,
            2,
            candidate_role,
            None,
            1,
        )
        .unwrap(),
        PreparedLexicalSemanticResult::Ordering(core::cmp::Ordering::Less)
    );
    let scalar_roots = vec![
        ExecutionWord::atom(atom_registry::intern_atom(&long_left).index()).unwrap(),
        ExecutionWord::atom(atom_registry::intern_atom(&long_right).index()).unwrap(),
    ];
    for budget in [64, 1] {
        let mut roots = scalar_roots.clone();
        let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
        assert_eq!(
            try_finish_map_update_semantic_pair_for_test(
                &tuple_owner,
                &domain.lease,
                &capability,
                54,
                &mut workspace,
                &mut roots,
                PreparedLexicalSemanticPurpose::TotalOrder,
                0,
                1,
                None,
                budget,
            )
            .unwrap(),
            PreparedLexicalSemanticResult::Ordering(core::cmp::Ordering::Less)
        );
        assert_eq!(
            roots, scalar_roots,
            "scalar ordering admits no descendant roots"
        );
    }
    tuple_owner.close();
    owner.close();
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
    mut saw_nested_requester: Option<&mut bool>,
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
        if workspace.hybrid_schedules.iter().any(|schedule| {
            matches!(
                schedule.requester,
                PreparedMapUpdateSemanticTaskTarget::HybridOrder(_)
            )
        }) && let Some(observed) = saw_nested_requester.as_deref_mut()
        {
            *observed = true;
        }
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
            | PreparedMapUpdateCandidateSemanticProgress::NeedBindingCapacity {
                work_charged,
                ..
            }
            | PreparedMapUpdateCandidateSemanticProgress::NeedResidentIdentityCapacity {
                work_charged,
            }
            | PreparedMapUpdateCandidateSemanticProgress::NeedHybridScheduleCapacity {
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
            PreparedMapUpdateCandidateSemanticProgress::NeedBindingCapacity {
                work_charged: _,
                ..
            } => workspace.try_reserve_pending_binding_capacity().unwrap(),
            PreparedMapUpdateCandidateSemanticProgress::NeedResidentIdentityCapacity {
                work_charged: _,
            } => workspace
                .try_reserve_pending_resident_identity_capacity()
                .unwrap(),
            PreparedMapUpdateCandidateSemanticProgress::NeedHybridScheduleCapacity {
                work_charged: _,
            } => workspace
                .try_reserve_pending_hybrid_schedule_capacity()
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
            PreparedResidentMapSnapshotProgress::Pending { work_charged: 1 } => {}
            PreparedResidentMapSnapshotProgress::NeedPairCapacity {
                work_charged: 0, ..
            } => workspace.try_reserve_pending_pair_capacity().unwrap(),
            PreparedResidentMapSnapshotProgress::NeedBindingCapacity {
                work_charged: 0, ..
            } => workspace.try_reserve_pending_binding_capacity().unwrap(),
            PreparedResidentMapSnapshotProgress::NeedResidentIdentityCapacity {
                work_charged: 0,
            } => workspace
                .try_reserve_pending_resident_identity_capacity()
                .unwrap(),
            PreparedResidentMapSnapshotProgress::NeedScheduleCapacity { work_charged: 0 } => {
                workspace
                    .try_reserve_pending_hybrid_schedule_capacity()
                    .unwrap()
            }
            PreparedResidentMapSnapshotProgress::NeedResidentSemanticRoot {
                work_charged: 0,
                need,
            } => {
                if !*collected_pending_need
                    && matches!(
                        need.locus,
                        PreparedMapUpdateResidentSemanticRootLocus::SnapshotEntry { .. }
                    )
                {
                    let states = workspace
                        .hybrid_schedules
                        .iter()
                        .map(|schedule| (schedule.state, schedule.entries.clone()))
                        .collect::<Vec<_>>();
                    let pair_tasks = workspace.semantic.pair_tasks.clone();
                    let scalar_cursor = workspace.semantic.scalar_cursor;
                    let old_origins = Arc::clone(
                        &owner
                            .map_update_hamt_descriptor(roots[need.source_role()])
                            .unwrap()
                            .origins,
                    );
                    let lineage = Arc::clone(old_origins.lineage.as_ref().unwrap());
                    owner
                        .compact_stopped_roots(lease, RegionSetCollectionKind::Full, roots)
                        .unwrap();
                    let rewritten = owner
                        .map_update_hamt_descriptor(roots[need.source_role()])
                        .unwrap();
                    assert!(!Arc::ptr_eq(&old_origins, &rewritten.origins));
                    assert!(Arc::ptr_eq(
                        &lineage,
                        rewritten.origins.lineage.as_ref().unwrap(),
                    ));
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
                    assert_eq!(
                        workspace
                            .hybrid_schedules
                            .iter()
                            .map(|schedule| (schedule.state, schedule.entries.clone()))
                            .collect::<Vec<_>>(),
                        states
                    );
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
                if !*check_rejected_bind
                    && matches!(
                        need.locus,
                        PreparedMapUpdateResidentSemanticRootLocus::SnapshotEntry { .. }
                    )
                {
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

#[test]
fn lexical_hybrid_snapshot_crosses_same_vm_term_domains_and_collection() {
    let domain = Domain::new();
    let foreign = Domain::new_term_domain_in(domain.vm.clone());
    let cross_vm = Domain::new();
    let qualification = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&EtfTerm::Nil)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let capability = qualification.lexical_semantic_capability();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let store = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(domain.vm.clone(), Vec::new()).unwrap(),
    );
    let mut owner = RegionSetOwner::build(&domain.lease, hamt_only_input(&store, 1, 1)).unwrap();
    let mut map = external_word(1);
    for number in 1..=3 {
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let structural = proof.structural_fragment_segment(
            segment,
            WordCount::new(4).unwrap(),
            vec![
                proof.fragment_header(ObjectKind::Tuple, 1).unwrap(),
                proof.fragment_local(
                    crate::FragmentReferenceKind::Boxed,
                    segment,
                    WordOffset::new(2).unwrap(),
                ),
                proof.fragment_header(ObjectKind::Tuple, 1).unwrap(),
                proof.fragment_small(number).unwrap(),
            ],
            vec![
                proof
                    .fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Tuple),
                proof
                    .fragment_object_start(WordOffset::new(2).unwrap(), FragmentObjectShape::Tuple),
            ],
        );
        let root = proof.fragment_root_location(
            FragmentRootShape::Boxed,
            segment,
            WordOffset::new(0).unwrap(),
        );
        let (storage, _) = proof
            .fragment_storage_seal_candidate(vec![structural], vec![root])
            .seal()
            .unwrap()
            .into_parts();
        let shared = fragments
            .fragment_domain
            .begin_local(
                storage,
                fragments.fragment_domain.empty_local_manifest().unwrap(),
            )
            .unwrap()
            .seal()
            .unwrap()
            .into_shared()
            .unwrap();
        let group = shared.publish_roots().unwrap();
        let frozen_key = PersistentRoot::from_fragment_group(group, 0).unwrap();
        let hash = store.map_update_hash_for_test(&frozen_key).unwrap();
        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let element = builder.small(number)?;
            let inner = builder.tuple(&[element])?;
            let tuple = builder.tuple(&[inner])?;
            builder.select_result(tuple)
        })
        .unwrap()
        .prepare_same_vm_process_term_build(
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([])).unwrap(),
        )
        .unwrap();
        let built = owner
            .install_prepared_term_build(
                &domain.lease,
                Box::new([map]),
                RegionSetFragmentInstallVHeapBase::default(),
                plan,
            )
            .unwrap();
        if let Some(rewritten) = built.rewritten_existing_roots.as_ref() {
            map = rewritten[0];
        }
        let key = built.exported_root;
        let value = ExecutionWord::small(number * 10).unwrap();
        let receipt = owner
            .prepare_map_update_point_receipt(
                &domain.lease,
                78,
                0,
                map,
                1,
                key,
                2,
                value,
                hash,
                PreparedMapUpdatePointRoute::Missing { insertion: 0 },
            )
            .unwrap();
        let RegionSetMapUpdatePointCommit::Changed {
            rewritten_existing_roots,
            result_root_ordinal,
            ..
        } = owner
            .install_prepared_map_update_point(
                &domain.lease,
                78,
                Box::new([map, key, value]),
                receipt,
            )
            .unwrap()
        else {
            panic!("the new tuple key publishes a resident overlay")
        };
        map = rewritten_existing_roots[result_root_ordinal];
    }
    let key_number = |owner: &RegionSetOwner, key: ExecutionWord| {
        let DecodedExecutionWord::Direct(key) = key.decode().unwrap() else {
            panic!("the admitted tuple key must remain direct");
        };
        let source = LiveB5Source::open_region_set_detach(owner).unwrap();
        let (space, start, _) = source
            .direct_coordinate(key, RelocationWordLocation::Root(0))
            .unwrap();
        let DecodedExecutionWord::Direct(inner) = source
            .word(space, start + 1)
            .unwrap()
            .decode_execution()
            .unwrap()
            .decode()
            .unwrap()
        else {
            panic!("the outer tuple must retain its compound child")
        };
        let (space, start, _) = source
            .direct_coordinate(inner, RelocationWordLocation::Root(0))
            .unwrap();
        source
            .word(space, start + 1)
            .unwrap()
            .decode_execution()
            .unwrap()
            .decode()
            .unwrap()
    };
    let mut cross_vm_workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
    cross_vm_workspace.receipt_update_generation = Some(79);
    cross_vm_workspace.receipt_source =
        Some(PreparedMapUpdateSemanticReceiptSource::ResidentRole(0));
    assert!(matches!(
        owner.start_or_resume_resident_map_snapshot(
            &cross_vm.lease,
            79,
            &mut cross_vm_workspace,
            PreparedMapUpdateResidentRootSet::new(&[map], &[]),
            &capability,
            0,
            0,
            RegionSetPersistentMapSnapshotDirection::Forward,
            RegionSetPersistentMapSnapshotRole::Association,
            PreparedResidentMapSnapshotOrder::ExactKey,
            0,
        ),
        Err(PreparedMapUpdateCandidateSemanticFailure {
            rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                PreparedMapUpdateSemanticPlanRejection::TermDomain(
                    TermDomainClockRejection::DomainMismatch
                )
            ),
            work_charged: 0,
        })
    ));
    assert_eq!(
        cross_vm_workspace.receipt_update_generation,
        Some(79),
        "cross-VM rejection precedes workspace clearing"
    );
    assert_eq!(
        cross_vm_workspace.receipt_source,
        Some(PreparedMapUpdateSemanticReceiptSource::ResidentRole(0)),
        "cross-VM rejection leaves the retained receipt exact"
    );
    let mut stale_roots = vec![map];
    let mut stale_workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
    let mut stale_rejected_bind = false;
    let mut skip_stale_collection = true;
    assert!(matches!(
        finish_resident_snapshot_entry_for_test(
            &mut owner,
            &foreign.lease,
            &capability,
            80,
            &mut stale_workspace,
            &mut stale_roots,
            0,
            RegionSetPersistentMapSnapshotDirection::Forward,
            RegionSetPersistentMapSnapshotRole::Association,
            PreparedResidentMapSnapshotOrder::ExactKey,
            &mut stale_rejected_bind,
            &mut skip_stale_collection,
        ),
        PreparedResidentMapSnapshotProgress::Ready { .. }
    ));
    owner.advance_scope_epoch_for_test(&domain.lease).unwrap();
    assert!(matches!(
        owner.start_or_resume_resident_map_snapshot(
            &foreign.lease,
            80,
            &mut stale_workspace,
            PreparedMapUpdateResidentRootSet::new(&stale_roots, &[]),
            &capability,
            0,
            1,
            RegionSetPersistentMapSnapshotDirection::Forward,
            RegionSetPersistentMapSnapshotRole::Association,
            PreparedResidentMapSnapshotOrder::ExactKey,
            1,
        ),
        Err(PreparedMapUpdateCandidateSemanticFailure {
            rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                PreparedMapUpdateSemanticPlanRejection::SourceChanged
            ),
            work_charged: 0,
        })
    ));

    let mut roots = vec![map];
    let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
    let mut collected_pending_need = false;
    let mut observed_nested_source = false;
    let mut observed = Vec::new();
    for position in 0..3 {
        let entry = loop {
            let progress = owner
                .start_or_resume_resident_map_snapshot(
                    &foreign.lease,
                    81,
                    &mut workspace,
                    PreparedMapUpdateResidentRootSet::new(&roots, &[]),
                    &capability,
                    0,
                    position,
                    RegionSetPersistentMapSnapshotDirection::Forward,
                    RegionSetPersistentMapSnapshotRole::Association,
                    PreparedResidentMapSnapshotOrder::ExactKey,
                    1,
                )
                .unwrap();
            match progress {
                PreparedResidentMapSnapshotProgress::Pending { work_charged: 1 } => {}
                PreparedResidentMapSnapshotProgress::NeedPairCapacity {
                    work_charged: 0, ..
                } => workspace.try_reserve_pending_pair_capacity().unwrap(),
                PreparedResidentMapSnapshotProgress::NeedBindingCapacity {
                    work_charged: 0,
                    ..
                } => workspace.try_reserve_pending_binding_capacity().unwrap(),
                PreparedResidentMapSnapshotProgress::NeedScheduleCapacity { work_charged: 0 } => {
                    workspace
                        .try_reserve_pending_hybrid_schedule_capacity()
                        .unwrap()
                }
                PreparedResidentMapSnapshotProgress::NeedResidentIdentityCapacity {
                    work_charged: 0,
                } => workspace
                    .try_reserve_pending_resident_identity_capacity()
                    .unwrap(),
                PreparedResidentMapSnapshotProgress::NeedResidentSemanticRoot {
                    work_charged: 0,
                    need,
                } => {
                    observed_nested_source |= need.source_role() > 0;
                    if !collected_pending_need && need.source_role() > 0 {
                        owner
                            .compact_stopped_roots(
                                &domain.lease,
                                RegionSetCollectionKind::Full,
                                &mut roots,
                            )
                            .unwrap();
                        owner
                            .refresh_lexical_map_update_candidate_semantics_after_collection(
                                &foreign.lease,
                                &capability,
                                81,
                                &mut workspace,
                                &roots,
                                &[],
                            )
                            .unwrap();
                        assert!(workspace.expects_resident_semantic_root(&need));
                        collected_pending_need = true;
                    }
                    let mut child = ExecutionWord::nil();
                    owner
                        .fulfill_lexical_map_update_resident_semantic_root(
                            &foreign.lease,
                            &capability,
                            roots[need.source_role()],
                            81,
                            need.source_role(),
                            &need,
                            &mut child,
                        )
                        .unwrap();
                    let child_role = roots.len();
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
                PreparedResidentMapSnapshotProgress::Ready {
                    work_charged: 0,
                    entry,
                    has_more,
                } => {
                    assert_eq!(has_more, position < 2);
                    break entry;
                }
                progress => panic!("hybrid snapshot returned {progress:?}"),
            }
        };
        assert_eq!(entry.base_checkpoint(), None);
        let key = key_number(&owner, roots[entry.key_role().unwrap()]);
        let value = roots[entry.value_role().unwrap()].decode().unwrap();
        observed.push((key, value));
        if position < 2 {
            owner.advance_scope_epoch_for_test(&domain.lease).unwrap();
            owner
                .refresh_lexical_map_update_candidate_semantics_after_collection(
                    &foreign.lease,
                    &capability,
                    81,
                    &mut workspace,
                    &roots,
                    &[],
                )
                .unwrap();
        }
    }
    assert_eq!(
        observed,
        vec![
            (
                DecodedExecutionWord::Small(1),
                DecodedExecutionWord::Small(10)
            ),
            (
                DecodedExecutionWord::Small(2),
                DecodedExecutionWord::Small(20)
            ),
            (
                DecodedExecutionWord::Small(3),
                DecodedExecutionWord::Small(30)
            ),
        ]
    );
    assert!(matches!(
        owner
            .start_or_resume_resident_map_snapshot(
                &foreign.lease,
                81,
                &mut workspace,
                PreparedMapUpdateResidentRootSet::new(&roots, &[]),
                &capability,
                0,
                3,
                RegionSetPersistentMapSnapshotDirection::Forward,
                RegionSetPersistentMapSnapshotRole::Association,
                PreparedResidentMapSnapshotOrder::ExactKey,
                1,
            )
            .unwrap(),
        PreparedResidentMapSnapshotProgress::End { work_charged: 0 }
    ));
    assert!(collected_pending_need);
    assert!(
        observed_nested_source,
        "nested keys must request a descendant of an admitted role"
    );

    let mut representation_roots = vec![roots[0]];
    let mut representation = PreparedMapUpdateCandidateSemanticWorkspace::new();
    let mut rejected_bind = false;
    let mut skip_hybrid_collection = true;
    let PreparedResidentMapSnapshotProgress::Ready {
        entry,
        has_more: true,
        ..
    } = finish_resident_snapshot_entry_for_test(
        &mut owner,
        &domain.lease,
        &capability,
        82,
        &mut representation,
        &mut representation_roots,
        0,
        RegionSetPersistentMapSnapshotDirection::Reverse,
        RegionSetPersistentMapSnapshotRole::Key,
        PreparedResidentMapSnapshotOrder::Representation,
        &mut rejected_bind,
        &mut skip_hybrid_collection,
    )
    else {
        panic!("the reverse representation snapshot must expose a resident overlay key")
    };
    assert_eq!(entry.base_checkpoint(), None);
    assert_eq!(entry.value_role(), None);
    assert!(matches!(
        key_number(&owner, representation_roots[entry.key_role().unwrap()]),
        DecodedExecutionWord::Small(1..=3)
    ));

    owner.close();
}

#[test]
fn resident_snapshot_sees_base_pruned_overlay_in_representation_and_exact_order() {
    let domain = Domain::new();
    let qualification = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&EtfTerm::Nil)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let capability = qualification.lexical_semantic_capability();
    let store = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domain.vm.clone(),
            vec![(persistent_small(2), persistent_small(20))],
        )
        .unwrap(),
    );
    let overlay_hash = store
        .map_update_hash_for_test(&persistent_small(1))
        .unwrap();
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![Some(ResidentDescriptorInput::MapOrigin(
                ResidentMapOriginDescriptor::new([
                    ExecutionWord::small(1).unwrap(),
                    ExecutionWord::small(99).unwrap(),
                ]),
            ))]
            .into_boxed_slice(),
            hamt_descriptors: vec![hybrid_hamt_descriptor_for_store_origin_hash(
                store,
                1,
                1,
                overlay_hash,
            )]
            .into_boxed_slice(),
            descriptor_capacity: 2,
        },
    )
    .unwrap();

    let mut run = |order| {
        let mut roots = vec![external_word(2)];
        let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
        let mut rejected_bind = false;
        let mut collected_pending_need = order != PreparedResidentMapSnapshotOrder::Representation;
        let mut entries = Vec::new();
        for position in 0..2 {
            let progress = finish_resident_snapshot_entry_for_test(
                &mut owner,
                &domain.lease,
                &capability,
                71,
                &mut workspace,
                &mut roots,
                position,
                RegionSetPersistentMapSnapshotDirection::Forward,
                RegionSetPersistentMapSnapshotRole::Association,
                order,
                &mut rejected_bind,
                &mut collected_pending_need,
            );
            let PreparedResidentMapSnapshotProgress::Ready {
                entry, has_more, ..
            } = progress
            else {
                panic!("snapshot ended before its witnessed length")
            };
            assert_eq!(has_more, position == 0);
            entries.push(entry);
        }
        assert!(matches!(
            finish_resident_snapshot_entry_for_test(
                &mut owner,
                &domain.lease,
                &capability,
                71,
                &mut workspace,
                &mut roots,
                2,
                RegionSetPersistentMapSnapshotDirection::Forward,
                RegionSetPersistentMapSnapshotRole::Association,
                order,
                &mut rejected_bind,
                &mut collected_pending_need,
            ),
            PreparedResidentMapSnapshotProgress::End { .. }
        ));
        (entries, roots, rejected_bind, collected_pending_need)
    };

    let (representation, representation_roots, rejected_bind, collected_pending_need) =
        run(PreparedResidentMapSnapshotOrder::Representation);
    assert!(
        rejected_bind,
        "task-free snapshot needs reject stale binding"
    );
    assert!(
        collected_pending_need,
        "a precollection SnapshotEntry need must fulfill after refresh"
    );
    assert!(matches!(
        representation[0].checkpoint,
        Some(PreparedMapUpdateHybridEntryCheckpoint::Base(_))
    ));
    assert!(matches!(
        representation[1].checkpoint,
        Some(PreparedMapUpdateHybridEntryCheckpoint::Overlay(_))
    ));
    assert_eq!(
        representation_roots[representation[1].key_role.unwrap()].decode(),
        Ok(DecodedExecutionWord::Small(1))
    );
    assert_eq!(
        representation_roots[representation[1].value_role.unwrap()].decode(),
        Ok(DecodedExecutionWord::Small(99))
    );

    let (ordered, ordered_roots, _, _) = run(PreparedResidentMapSnapshotOrder::ExactKey);
    assert!(matches!(
        ordered[0].checkpoint,
        Some(PreparedMapUpdateHybridEntryCheckpoint::Overlay(_))
    ));
    assert_eq!(
        ordered_roots[ordered[0].key_role.unwrap()].decode(),
        Ok(DecodedExecutionWord::Small(1))
    );
    assert!(matches!(
        ordered[1].checkpoint,
        Some(PreparedMapUpdateHybridEntryCheckpoint::Base(_))
    ));
    owner.close();
}

#[test]
fn resident_snapshot_collapses_duplicate_overlay_roles_without_owner_escape() {
    let domain = Domain::new();
    let qualification = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&EtfTerm::Nil)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let capability = qualification.lexical_semantic_capability();
    let store = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domain.vm.clone(),
            vec![(persistent_small(2), persistent_small(20))],
        )
        .unwrap(),
    );
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(ResidentDescriptorInput::MapOrigin(
                    ResidentMapOriginDescriptor::new([external_word(2), external_word(2)]),
                )),
                Some(ResidentDescriptorInput::FlatMap(
                    ResidentFlatMapDescriptor::new(
                        1,
                        FlatMapPhysicalOrder::CanonicalAtBuild,
                        vec![
                            ExecutionWord::small(7).unwrap(),
                            ExecutionWord::small(70).unwrap(),
                        ]
                        .into_boxed_slice(),
                    )
                    .unwrap(),
                )),
            ]
            .into_boxed_slice(),
            hamt_descriptors: vec![hybrid_hamt_descriptor_for_store_origin_hash(
                store, 2, 1, 17,
            )]
            .into_boxed_slice(),
            descriptor_capacity: 3,
        },
    )
    .unwrap();
    let mut roots = vec![external_word(3)];
    let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
    let mut rejected_bind = false;
    let mut collected_pending_need = true;
    let first = finish_resident_snapshot_entry_for_test(
        &mut owner,
        &domain.lease,
        &capability,
        72,
        &mut workspace,
        &mut roots,
        1,
        RegionSetPersistentMapSnapshotDirection::Forward,
        RegionSetPersistentMapSnapshotRole::Association,
        PreparedResidentMapSnapshotOrder::Representation,
        &mut rejected_bind,
        &mut collected_pending_need,
    );
    let PreparedResidentMapSnapshotProgress::Ready { entry, .. } = first else {
        panic!("the overlay entry must be visible")
    };
    assert_eq!(entry.key_role, entry.value_role);
    assert_eq!(
        roots.len(),
        2,
        "the duplicate tail role was retired exactly"
    );
    assert!(workspace.pending_resident_root.is_none());
    assert!(workspace.pending_resident_role.is_none());
    owner.close();
}

#[test]
fn resident_snapshot_orders_a_detached_store_without_overlay_state() {
    let domain = Domain::new();
    let qualification = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&EtfTerm::Nil)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let capability = qualification.lexical_semantic_capability();
    let store = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domain.vm.clone(),
            vec![
                (persistent_small(2), persistent_small(20)),
                (persistent_small(1), persistent_small(10)),
            ],
        )
        .unwrap(),
    );
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            hamt_descriptors: vec![hamt_descriptor_for_store(&store, 0)].into_boxed_slice(),
            descriptor_capacity: 1,
        },
    )
    .unwrap();
    let mut roots = vec![external_word(1)];
    let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
    let mut rejected_bind = false;
    let mut collected_pending_need = true;
    for position in 0..2 {
        let PreparedResidentMapSnapshotProgress::Ready { entry, .. } =
            finish_resident_snapshot_entry_for_test(
                &mut owner,
                &domain.lease,
                &capability,
                73,
                &mut workspace,
                &mut roots,
                position,
                RegionSetPersistentMapSnapshotDirection::Forward,
                RegionSetPersistentMapSnapshotRole::Association,
                PreparedResidentMapSnapshotOrder::ExactKey,
                &mut rejected_bind,
                &mut collected_pending_need,
            )
        else {
            panic!("the detached Store schedule must expose both entries")
        };
        assert!(matches!(
            entry.checkpoint,
            Some(PreparedMapUpdateHybridEntryCheckpoint::Base(_))
        ));
        assert_eq!(entry.key_role, None);
        assert_eq!(entry.value_role, None);
    }
    assert!(!rejected_bind);
    assert!(matches!(
        workspace.hybrid_schedules[0].version.overlay,
        PreparedMapUpdateHybridOverlayVersion::Detached
    ));
    owner.close();
}

fn finish_fragment_detach_session_for_test(
    owner: &mut RegionSetOwner,
    lease: &SchedulerTermLease,
    session: &mut RegionSetFragmentDetachSession,
) {
    for _ in 0..16_384 {
        let progress = owner
            .advance_fragment_root_batch_detach(lease, session)
            .unwrap_or_else(|rejection| {
                panic!(
                    "detach failed at cursor {}, current {:?}: {rejection:?}",
                    session.hybrid.cursor,
                    session.hybrid.current.as_ref().map(|current| (
                        current.hybrid_ordinal,
                        current.position,
                        current.semantic_roots.len(),
                        current.entry.is_some(),
                    )),
                )
            });
        match progress {
            RegionSetFragmentDetachProgress::Pending {
                work_charged: 0 | 1,
            } => {}
            RegionSetFragmentDetachProgress::NeedCapacity {
                work_charged: 0,
                need,
            } => owner
                .try_reserve_fragment_root_batch_detach_capacity(session, need)
                .unwrap(),
            RegionSetFragmentDetachProgress::NeedResidentSemanticRoot {
                work_charged: 0,
                need,
                placeholder_prepared: false,
            } => owner
                .prepare_fragment_root_batch_detach_semantic_root(session, &need)
                .unwrap(),
            RegionSetFragmentDetachProgress::NeedResidentSemanticRoot {
                work_charged: 0,
                need,
                placeholder_prepared: true,
            } => owner
                .fulfill_fragment_root_batch_detach_semantic_root(lease, session, &need)
                .unwrap(),
            RegionSetFragmentDetachProgress::Ready { work_charged: 0 } => return,
            _ => panic!("detach session returned an unexpected progress shape"),
        }
    }
    panic!("detach session did not remain bounded");
}

fn detached_store_small_pairs(store: &PersistentMapStore) -> Vec<(i64, i64)> {
    let mut pairs = store
        .persistent_term_snapshot()
        .unwrap()
        .into_iter()
        .map(|(key, value)| {
            let PersistentMapPairRoot::Inline(key) = key else {
                panic!("test key must remain a portable small")
            };
            let PersistentMapPairRoot::Inline(value) = value else {
                panic!("test value must remain a portable small")
            };
            (key.as_small().unwrap(), value.as_small().unwrap())
        })
        .collect::<Vec<_>>();
    pairs.sort_unstable();
    pairs
}

#[test]
fn nested_store_owned_fragment_seal_is_bounded_and_retains_exact_store() {
    let domain = Domain::new();
    let foreign = Domain::new();
    let store = persistent_store(&domain);
    let probe = Arc::downgrade(&store);
    let edge = PersistentNestedStoreEdge::from_shared(Arc::clone(&store));
    assert!(seal_nested_store_owned_fragment(&foreign.lease, &edge).is_err());
    let (fragment, report) = seal_nested_store_owned_fragment(&domain.lease, &edge).unwrap();
    assert_eq!(report.published_words_scanned, 3);
    assert_eq!(report.objects_indexed, 1);
    assert_eq!(report.roots_checked, 1);
    let many = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domain.vm.clone(),
            (0..64)
                .map(|value| (persistent_small(value), persistent_small(value + 100)))
                .collect(),
        )
        .unwrap(),
    );
    let many_edge = PersistentNestedStoreEdge::from_shared(many);
    let (many_fragment, many_report) =
        seal_nested_store_owned_fragment(&domain.lease, &many_edge).unwrap();
    assert_eq!(
        many_report.published_words_scanned,
        report.published_words_scanned
    );
    assert_eq!(many_report.objects_indexed, report.objects_indexed);
    assert_eq!(many_report.roots_checked, report.roots_checked);
    drop(many_fragment);
    drop(many_edge);
    drop(edge);
    drop(store);
    assert!(probe.upgrade().is_some());
    let owned = fragment
        .into_detached_root(0)
        .unwrap()
        .into_owned()
        .unwrap();
    assert!(probe.upgrade().is_some());
    drop(owned);
    assert!(probe.upgrade().is_none());
}

#[test]
fn bounded_fragment_detach_materializes_hybrid_overlay_before_sealing() {
    let domain = Domain::new();
    let base = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domain.vm.clone(),
            vec![(persistent_small(2), persistent_small(20))],
        )
        .unwrap(),
    );
    let overlay_hash = base.map_update_hash_for_test(&persistent_small(1)).unwrap();
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![Some(ResidentDescriptorInput::MapOrigin(
                ResidentMapOriginDescriptor::new([
                    ExecutionWord::small(1).unwrap(),
                    ExecutionWord::small(99).unwrap(),
                ]),
            ))]
            .into_boxed_slice(),
            hamt_descriptors: vec![hybrid_hamt_descriptor_for_store_origin_hash(
                base,
                1,
                1,
                overlay_hash,
            )]
            .into_boxed_slice(),
            descriptor_capacity: 2,
        },
    )
    .unwrap();
    let root = external_word(2);
    let synchronous = owner
        .detach_fragment_root_batch(&domain.lease, &[root])
        .unwrap();
    assert_eq!(synchronous.report.exported_roots, 1);
    let mut synchronous_receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let synchronous_installed = synchronous_receiver
        .install_fragment_root_batch(
            &domain.lease,
            Box::new([]),
            synchronous.fragment,
            1,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let synchronous_descriptor = synchronous_receiver
        .project_hamt_descriptor(root_descriptor_reference(
            &synchronous_receiver,
            synchronous_installed.exported_roots[0],
        ))
        .unwrap();
    assert!(synchronous_descriptor.origins.is_empty());
    assert_eq!(
        detached_store_small_pairs(&synchronous_descriptor.store),
        vec![(1, 99), (2, 20)]
    );
    synchronous_receiver.close();

    let mut session = owner
        .start_fragment_root_batch_detach(&domain.lease, vec![root])
        .unwrap();
    finish_fragment_detach_session_for_test(&mut owner, &domain.lease, &mut session);
    let detached = owner
        .finish_fragment_root_batch_detach(&domain.lease, session)
        .unwrap();
    assert_eq!(
        detached.report.exported_roots, 1,
        "only the final map root is published"
    );

    let mut receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let installed = receiver
        .install_fragment_root_batch(
            &domain.lease,
            Box::new([]),
            detached.fragment,
            1,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let descriptor = receiver
        .project_hamt_descriptor(root_descriptor_reference(
            &receiver,
            installed.exported_roots[0],
        ))
        .unwrap();
    assert!(matches!(
        &descriptor.semantic,
        HamtSemanticAuthority::Detached { .. }
    ));
    assert!(descriptor.origins.is_empty());
    assert_eq!(
        detached_store_small_pairs(&descriptor.store),
        vec![(1, 99), (2, 20)],
        "the pruned base plus replacement/insertion overlay is the detached logical map"
    );
    receiver.close();
    owner.close();
}

fn compact_fragment_detach_session_for_test(
    owner: &mut RegionSetOwner,
    lease: &SchedulerTermLease,
    session: &mut RegionSetFragmentDetachSession,
) {
    let mut roots = Vec::new();
    roots.try_reserve_exact(session.root_count()).unwrap();
    session.visit_roots_mut(|root| roots.push(*root));
    assert_eq!(roots.len(), session.root_count());
    owner
        .compact_stopped_roots(lease, RegionSetCollectionKind::Full, &mut roots)
        .unwrap();
    let mut rewritten = roots.into_iter();
    session.visit_roots_mut(|root| {
        *root = rewritten
            .next()
            .expect("collection rewrites every session root");
    });
    assert!(rewritten.next().is_none());
    owner
        .refresh_fragment_root_batch_detach_after_collection(lease, session)
        .unwrap();
}

#[test]
fn bounded_fragment_detach_retains_needs_across_refusal_gc_and_put_retry() {
    let domain = Domain::new();
    let base = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domain.vm.clone(),
            vec![(persistent_small(2), persistent_small(20))],
        )
        .unwrap(),
    );
    let overlay_hash = base.map_update_hash_for_test(&persistent_small(1)).unwrap();
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(big_int(ResidentBigIntSign::Positive, &[99, 1])),
                Some(ResidentDescriptorInput::MapOrigin(
                    ResidentMapOriginDescriptor::new([
                        ExecutionWord::small(1).unwrap(),
                        external_word(1),
                    ]),
                )),
            ]
            .into_boxed_slice(),
            hamt_descriptors: vec![hybrid_hamt_descriptor_for_store_origin_hash(
                base,
                2,
                2,
                overlay_hash,
            )]
            .into_boxed_slice(),
            descriptor_capacity: 3,
        },
    )
    .unwrap();
    let root = external_word(3);
    let mut session = owner
        .start_fragment_root_batch_detach(&domain.lease, vec![root])
        .unwrap();
    let mut refused_capacity = false;
    let mut collected_need = false;
    let mut collected_entry = false;
    let mut collected_partial_entry = false;
    let mut retried_put = false;
    for _ in 0..16_384 {
        if !collected_entry
            && session
                .hybrid
                .current
                .as_ref()
                .and_then(|current| current.entry.as_ref())
                .is_some_and(|entry| entry.key.is_none() && entry.value.is_none())
        {
            let roots_without_entry = session.roots.len()
                + session.traversal.nodes.len()
                + session
                    .hybrid
                    .current
                    .as_ref()
                    .unwrap()
                    .semantic_roots
                    .len();
            assert_eq!(
                session.root_count(),
                roots_without_entry + 2,
                "the in-progress Hybrid key and value remain collection roots"
            );
            compact_fragment_detach_session_for_test(&mut owner, &domain.lease, &mut session);
            collected_entry = true;
            continue;
        }
        if !collected_partial_entry
            && session
                .hybrid
                .current
                .as_ref()
                .and_then(|current| current.entry.as_ref())
                .is_some_and(|entry| entry.key.is_some() && entry.value.is_none())
        {
            let roots_without_entry = session.roots.len()
                + session.traversal.nodes.len()
                + session
                    .hybrid
                    .current
                    .as_ref()
                    .unwrap()
                    .semantic_roots
                    .len();
            assert_eq!(
                session.root_count(),
                roots_without_entry + 1,
                "only the unresolved Hybrid value remains a collection root"
            );
            compact_fragment_detach_session_for_test(&mut owner, &domain.lease, &mut session);
            collected_partial_entry = true;
            continue;
        }
        if !retried_put
            && session.hybrid.current.as_ref().is_some_and(|current| {
                current
                    .entry
                    .as_ref()
                    .is_some_and(|entry| entry.key.is_some() && entry.value.is_some())
            })
        {
            let current = session.hybrid.current.as_ref().unwrap();
            let position = current.position;
            assert_eq!(current.store.len(), 1);
            assert_eq!(
                current
                    .entry
                    .as_ref()
                    .and_then(|entry| entry.value.as_ref())
                    .and_then(PersistentRoot::fragment_backing_strong_count),
                Some(1),
                "the compound overlay value owns one independently replaceable Fragment"
            );
            assert!(
                session.hybrid.detached_roots.is_empty(),
                "direct Fragment roots are not memoized across map entries"
            );
            arm_persistent_map_fault(PersistentMapFault::BeforeKernelMutation);
            assert!(matches!(
                owner
                    .advance_fragment_root_batch_detach(&domain.lease, &mut session)
                    .unwrap(),
                RegionSetFragmentDetachProgress::NeedEntryAllocation { work_charged: 0 }
            ));
            assert_eq!(
                session.hybrid.current.as_ref().unwrap().position,
                position,
                "allocation refusal retains the completed entry without replay"
            );
            let restored = session.hybrid.current.as_ref().unwrap();
            assert_eq!(restored.store.len(), 1);
            assert_eq!(
                restored
                    .entry
                    .as_ref()
                    .and_then(|entry| entry.value.as_ref())
                    .and_then(PersistentRoot::fragment_backing_strong_count),
                Some(1),
                "allocation refusal restores the exact exclusive Fragment owner"
            );
            retried_put = true;
            continue;
        }
        match owner
            .advance_fragment_root_batch_detach(&domain.lease, &mut session)
            .unwrap()
        {
            RegionSetFragmentDetachProgress::Pending { work_charged: 1 } => {}
            RegionSetFragmentDetachProgress::NeedCapacity {
                work_charged: 0,
                need,
            } => {
                if !refused_capacity {
                    let root_count = session.root_count();
                    assert!(matches!(
                        owner
                            .advance_fragment_root_batch_detach(&domain.lease, &mut session)
                            .unwrap(),
                        RegionSetFragmentDetachProgress::NeedCapacity {
                            work_charged: 0,
                            need: repeated,
                        } if repeated == need
                    ));
                    assert_eq!(session.root_count(), root_count);
                    refused_capacity = true;
                }
                owner
                    .try_reserve_fragment_root_batch_detach_capacity(&mut session, need)
                    .unwrap();
            }
            RegionSetFragmentDetachProgress::NeedResidentSemanticRoot {
                work_charged: 0,
                need,
                placeholder_prepared: false,
            } => {
                owner
                    .prepare_fragment_root_batch_detach_semantic_root(&mut session, &need)
                    .unwrap();
                if !collected_need {
                    compact_fragment_detach_session_for_test(
                        &mut owner,
                        &domain.lease,
                        &mut session,
                    );
                    collected_need = true;
                }
            }
            RegionSetFragmentDetachProgress::NeedResidentSemanticRoot {
                work_charged: 0,
                need,
                placeholder_prepared: true,
            } => owner
                .fulfill_fragment_root_batch_detach_semantic_root(
                    &domain.lease,
                    &mut session,
                    &need,
                )
                .unwrap(),
            RegionSetFragmentDetachProgress::Ready { work_charged: 0 } => break,
            _ => panic!("detach session returned an unexpected progress shape"),
        }
    }
    assert!(refused_capacity);
    assert!(collected_need);
    assert!(collected_entry);
    assert!(collected_partial_entry);
    assert!(retried_put);
    let detached = owner
        .finish_fragment_root_batch_detach(&domain.lease, session)
        .unwrap();
    drop(detached.fragment);
    owner.close();
}

#[test]
fn partial_hybrid_detach_cancellation_retains_resource_until_retirement() {
    let domain = Domain::new();
    let (resource_ref, _close_calls, drops) = resource_fixture(None);
    let base = Arc::new(PersistentMapStore::new_hamt_dynamic(domain.vm.clone()));
    let overlay_hash = base.map_update_hash_for_test(&persistent_small(1)).unwrap();
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(resource(resource_ref)),
                Some(ResidentDescriptorInput::MapOrigin(
                    ResidentMapOriginDescriptor::new([
                        ExecutionWord::small(1).unwrap(),
                        external_word(1),
                    ]),
                )),
            ]
            .into_boxed_slice(),
            hamt_descriptors: vec![hybrid_hamt_descriptor_for_store_origin_hash(
                base,
                2,
                2,
                overlay_hash,
            )]
            .into_boxed_slice(),
            descriptor_capacity: 3,
        },
    )
    .unwrap();
    let mut session = owner
        .start_fragment_root_batch_detach(&domain.lease, vec![external_word(3)])
        .unwrap();
    let mut partial_value = false;
    for _ in 0..16_384 {
        if session
            .hybrid
            .current
            .as_ref()
            .and_then(|current| current.entry.as_ref())
            .is_some_and(|entry| entry.value.is_some())
        {
            partial_value = true;
            break;
        }
        match owner
            .advance_fragment_root_batch_detach(&domain.lease, &mut session)
            .unwrap()
        {
            RegionSetFragmentDetachProgress::Pending {
                work_charged: 0 | 1,
            } => {}
            RegionSetFragmentDetachProgress::NeedCapacity {
                work_charged: 0,
                need,
            } => owner
                .try_reserve_fragment_root_batch_detach_capacity(&mut session, need)
                .unwrap(),
            RegionSetFragmentDetachProgress::NeedResidentSemanticRoot {
                work_charged: 0,
                need,
                placeholder_prepared: false,
            } => owner
                .prepare_fragment_root_batch_detach_semantic_root(&mut session, &need)
                .unwrap(),
            RegionSetFragmentDetachProgress::NeedResidentSemanticRoot {
                work_charged: 0,
                need,
                placeholder_prepared: true,
            } => owner
                .fulfill_fragment_root_batch_detach_semantic_root(
                    &domain.lease,
                    &mut session,
                    &need,
                )
                .unwrap(),
            _ => panic!("partial resource detach returned unexpected progress"),
        }
    }
    assert!(
        partial_value,
        "the bounded detach reaches an owned value before map publication"
    );
    assert_eq!(session.hybrid.current.as_ref().unwrap().position, 0);
    let cancellation = session.into_cancellation();
    owner.close();
    assert_eq!(
        drops.load(Ordering::SeqCst),
        0,
        "only immutable cancellation sources retain the resource after owner close"
    );
    cancellation.retire().unwrap();
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

#[test]
fn bounded_fragment_detach_rejects_an_active_hybrid_cycle_without_mutation() {
    let domain = Domain::new();
    let base = Arc::new(PersistentMapStore::new_hamt_dynamic(domain.vm.clone()));
    let overlay_hash = base.map_update_hash_for_test(&persistent_small(1)).unwrap();
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![Some(ResidentDescriptorInput::MapOrigin(
                ResidentMapOriginDescriptor::new([
                    ExecutionWord::small(1).unwrap(),
                    ExecutionWord::nil(),
                ]),
            ))]
            .into_boxed_slice(),
            hamt_descriptors: vec![hybrid_hamt_descriptor_for_store_origin_hash(
                base,
                1,
                1,
                overlay_hash,
            )]
            .into_boxed_slice(),
            descriptor_capacity: 2,
        },
    )
    .unwrap();
    let root = external_word(2);
    owner
        .overwrite_descriptor_child_for_test(NonZeroU32::new(1).unwrap(), 1, root)
        .unwrap();
    let before = owner_projection_state(&owner);
    assert!(matches!(
        owner.start_fragment_root_batch_detach(&domain.lease, vec![root]),
        Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant)
    ));
    assert_eq!(owner_projection_state(&owner), before);
    owner.close();
}

#[test]
fn bounded_fragment_detach_materializes_nested_shared_hybrid_dag_once() {
    let domain = Domain::new();
    let child_base = Arc::new(PersistentMapStore::new_hamt_dynamic(domain.vm.clone()));
    let child_hash = child_base
        .map_update_hash_for_test(&persistent_small(3))
        .unwrap();
    let parent_base = Arc::new(PersistentMapStore::new_hamt_dynamic(domain.vm.clone()));
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(ResidentDescriptorInput::MapOrigin(
                    ResidentMapOriginDescriptor::new([
                        ExecutionWord::small(3).unwrap(),
                        ExecutionWord::small(30).unwrap(),
                    ]),
                )),
                Some(ResidentDescriptorInput::MapOrigin(
                    ResidentMapOriginDescriptor::new([external_word(3), external_word(3)]),
                )),
            ]
            .into_boxed_slice(),
            hamt_descriptors: vec![
                hybrid_hamt_descriptor_for_store_origin_hash(child_base, 2, 1, child_hash),
                hybrid_hamt_descriptor_for_store_origin_hash(parent_base, 3, 2, 17),
            ]
            .into_boxed_slice(),
            descriptor_capacity: 4,
        },
    )
    .unwrap();
    let roots = vec![external_word(4), external_word(3)];
    let root_count = roots.len();
    let mut session = owner
        .start_fragment_root_batch_detach(&domain.lease, roots)
        .unwrap();
    assert_eq!(session.traversal.hybrid_nodes.len(), 2);
    assert_eq!(session.hybrid.order.len(), 2);
    finish_fragment_detach_session_for_test(&mut owner, &domain.lease, &mut session);
    assert_eq!(session.hybrid.replacements.len(), 2);
    assert_eq!(
        session.hybrid.detached_roots.len(),
        1,
        "the repeated nested Hybrid key/value is detached once and cloned by owner"
    );
    let detached = owner
        .finish_fragment_root_batch_detach(&domain.lease, session)
        .unwrap();
    let mut receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let installed = receiver
        .install_fragment_root_batch(
            &domain.lease,
            Box::new([]),
            detached.fragment,
            root_count,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let parent = receiver
        .project_hamt_descriptor(root_descriptor_reference(
            &receiver,
            installed.exported_roots[0],
        ))
        .unwrap();
    let child = receiver
        .project_hamt_descriptor(root_descriptor_reference(
            &receiver,
            installed.exported_roots[1],
        ))
        .unwrap();
    assert_eq!(parent.store.len(), 1);
    let parent_pairs = parent.store.persistent_term_snapshot().unwrap();
    assert!(matches!(
        parent_pairs.as_slice(),
        [(
            PersistentMapPairRoot::NestedMap(_),
            PersistentMapPairRoot::NestedMap(_)
        )]
    ));
    assert_eq!(detached_store_small_pairs(&child.store), vec![(3, 30)]);
    receiver.close();
    owner.close();
}

#[test]
fn yielding_semantic_pair_rebinds_distinct_children_after_collection() {
    run_yielding_semantic_pair_rebinds_distinct_children_after_collection(false);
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
            hamt_descriptors: Box::new([]),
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
                step.reductions,
                failed_work.max(1) + 1,
                "charge the paired need and failed second child"
            );
            pair_retry_budget = Some(step.reductions);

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
                    if work_charged == step.reductions
            ));
            assert_eq!(Some(step.reductions), pair_retry_budget);
            assert_eq!(step.reductions, work_budget);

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
                assert!(step.reductions >= work_charged.max(1));
                assert!(step.reductions <= work_budget);
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedPairCapacity {
                work_charged, ..
            } => {
                assert!(work_charged <= work_budget);
                workspace.try_reserve_pending_pair_capacity().unwrap();
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedBindingCapacity {
                work_charged,
                ..
            } => {
                assert!(work_charged <= work_budget);
                workspace.try_reserve_pending_binding_capacity().unwrap();
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedResidentIdentityCapacity {
                work_charged,
            } => {
                assert!(work_charged <= work_budget);
                workspace
                    .try_reserve_pending_resident_identity_capacity()
                    .unwrap();
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedHybridScheduleCapacity {
                work_charged,
            } => {
                assert!(work_charged <= work_budget);
                workspace
                    .try_reserve_pending_hybrid_schedule_capacity()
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

#[test]
fn map_update_semantic_pair_orders_hybrid_entries_before_comparison() {
    const PRODUCTION_SEMANTIC_WORK_BUDGET: usize = 64;
    let domain = Domain::new();
    let qualification = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&EtfTerm::Nil)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let capability = qualification.lexical_semantic_capability();
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(ResidentDescriptorInput::MapOrigin(
                    ResidentMapOriginDescriptor::new([
                        ExecutionWord::small(0).unwrap(),
                        ExecutionWord::small(0).unwrap(),
                    ]),
                )),
                Some(ResidentDescriptorInput::FlatMap(
                    ResidentFlatMapDescriptor::new(
                        2,
                        FlatMapPhysicalOrder::CanonicalAtBuild,
                        vec![
                            ExecutionWord::small(0).unwrap(),
                            ExecutionWord::small(0).unwrap(),
                            ExecutionWord::small(1).unwrap(),
                            ExecutionWord::small(10).unwrap(),
                        ]
                        .into_boxed_slice(),
                    )
                    .unwrap(),
                )),
            ]
            .into_boxed_slice(),
            hamt_descriptors: vec![hybrid_hamt_descriptor_for_origin_pair(&domain, 2, 1, 0)]
                .into_boxed_slice(),
            descriptor_capacity: 3,
        },
    )
    .unwrap();
    let mut roots = vec![external_word(3), external_word(2)];
    let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
    let mut calls = 0_usize;
    let mut collected_during_order = false;
    let mut expect_fresh_projection = false;
    let mut observed_parent_projection_hit = false;
    let equal = loop {
        calls += 1;
        let work_budget = if expect_fresh_projection || observed_parent_projection_hit {
            1
        } else {
            PRODUCTION_SEMANTIC_WORK_BUDGET
        };
        ROOTED_SEMANTIC_PARENT_PROJECTION_HITS.with(|hits| hits.set(0));
        ROOTED_SEMANTIC_PARENT_PROJECTION_MISSES.with(|misses| misses.set(0));
        let progress = owner.start_or_resume_map_update_semantic_pair(
            &domain.lease,
            57,
            &mut workspace,
            PreparedMapUpdateResidentRootSet::new(&roots, &[]),
            &capability,
            PreparedLexicalSemanticPurpose::ExactEquality,
            PreparedLexicalSemanticOperandRef::Resident(roots[0]),
            Some(0),
            None,
            PreparedLexicalSemanticOperandRef::Resident(roots[1]),
            Some(1),
            None,
            work_budget,
        );
        let invocation_hits = ROOTED_SEMANTIC_PARENT_PROJECTION_HITS.with(|hits| hits.get());
        let invocation_misses =
            ROOTED_SEMANTIC_PARENT_PROJECTION_MISSES.with(|misses| misses.get());
        if invocation_hits > 0 {
            assert_eq!(
                work_budget, PRODUCTION_SEMANTIC_WORK_BUDGET,
                "a parent projection hit must occur inside one budget-64 invocation"
            );
            observed_parent_projection_hit = true;
        }
        if expect_fresh_projection {
            assert!(
                invocation_misses > 0,
                "collection must force parent requalification on the resumed call"
            );
            expect_fresh_projection = false;
        }
        let progress = progress.unwrap_or_else(|failure| {
                panic!(
                    "ordered Hybrid equality failed after {calls} calls, main capacity {}, main active {}, schedules {}: {failure:?}",
                    workspace.semantic.pair_tasks.capacity(),
                    workspace.semantic.is_active(),
                    workspace.hybrid_schedules.len(),
                )
            });
        let check_work_charged = |work_charged: usize, budget_one_charge: usize| {
            assert!(work_charged <= work_budget);
            if work_budget == 1 {
                assert_eq!(work_charged, budget_one_charge);
            }
        };
        match progress {
            PreparedMapUpdateCandidateSemanticProgress::Pending { work_charged } => {
                assert!(work_charged > 0);
                check_work_charged(work_charged, 1);
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedPairCapacity {
                work_charged, ..
            } => {
                check_work_charged(work_charged, 0);
                workspace.try_reserve_pending_pair_capacity().unwrap()
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedBindingCapacity {
                work_charged,
                ..
            } => {
                check_work_charged(work_charged, 0);
                workspace.try_reserve_pending_binding_capacity().unwrap()
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedResidentIdentityCapacity {
                work_charged,
            } => {
                check_work_charged(work_charged, 0);
                workspace
                    .try_reserve_pending_resident_identity_capacity()
                    .unwrap()
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedHybridScheduleCapacity {
                work_charged,
            } => {
                check_work_charged(work_charged, 0);
                workspace
                    .try_reserve_pending_hybrid_schedule_capacity()
                    .unwrap()
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRoot {
                work_charged,
                need,
            } => {
                check_work_charged(work_charged, 0);
                if !collected_during_order {
                    let state = workspace.hybrid_schedules[0].state;
                    let tasks = workspace.hybrid_schedules[0]
                        .order_semantic
                        .pair_tasks
                        .clone();
                    let scalar = workspace.hybrid_schedules[0].order_semantic.scalar_cursor;
                    assert!(matches!(
                        state,
                        PreparedMapUpdateHybridScheduleState::Order { .. }
                    ));
                    owner
                        .compact_stopped_roots(
                            &domain.lease,
                            RegionSetCollectionKind::Full,
                            &mut roots,
                        )
                        .unwrap();
                    owner
                        .refresh_map_update_candidate_semantics_after_collection(
                            &domain.lease,
                            57,
                            &mut workspace,
                            &roots,
                            &[],
                        )
                        .unwrap();
                    expect_fresh_projection = true;
                    assert_eq!(workspace.hybrid_schedules[0].state, state);
                    assert_eq!(
                        workspace.hybrid_schedules[0].order_semantic.pair_tasks,
                        tasks
                    );
                    assert_eq!(
                        workspace.hybrid_schedules[0].order_semantic.scalar_cursor,
                        scalar
                    );
                    assert!(workspace.expects_resident_semantic_root(&need));
                    collected_during_order = true;
                }
                let mut child = ExecutionWord::nil();
                owner
                    .fulfill_map_update_resident_semantic_root(
                        &domain.lease,
                        roots[need.source_role()],
                        57,
                        need.source_role(),
                        &need,
                        &mut child,
                    )
                    .unwrap();
                let role = roots.len();
                roots.push(child);
                workspace.bind_resident_semantic_root(&need, role).unwrap();
            }
            PreparedMapUpdateCandidateSemanticProgress::Ready {
                work_charged,
                equal,
            } => {
                check_work_charged(work_charged, 1);
                break equal;
            }
            other => panic!("ordered Hybrid equality returned {other:?}"),
        }
    };
    let schedule = &workspace.hybrid_schedules[0];
    assert!(collected_during_order);
    assert!(
        equal,
        "ordered state {:?}, entries {:?}, roots {:?}",
        schedule.state,
        schedule.entries,
        roots.iter().map(|word| word.raw()).collect::<Vec<_>>()
    );
    assert_eq!(
        schedule.state,
        PreparedMapUpdateHybridScheduleState::ReadyOrdered
    );
    assert!(matches!(
        schedule.entries[0].checkpoint,
        PreparedMapUpdateHybridEntryCheckpoint::Overlay(_)
    ));
    assert!(matches!(
        schedule.entries[1].checkpoint,
        PreparedMapUpdateHybridEntryCheckpoint::Base(_)
    ));
    assert!(
        observed_parent_projection_hit,
        "one production-budget call should reuse its parent projection"
    );
    assert!(!expect_fresh_projection);

    workspace.clear();
    roots.truncate(2);
    assert_eq!(
        try_finish_map_update_semantic_pair_for_test(
            &owner,
            &domain.lease,
            &capability,
            57,
            &mut workspace,
            &mut roots,
            PreparedLexicalSemanticPurpose::ExactEquality,
            1,
            0,
            None,
            8,
        )
        .unwrap(),
        PreparedLexicalSemanticResult::Equality(true),
        "resident Hybrid equality is symmetric"
    );

    workspace.clear();
    roots.truncate(2);
    assert_eq!(
        try_finish_map_update_semantic_pair_for_test(
            &owner,
            &domain.lease,
            &capability,
            57,
            &mut workspace,
            &mut roots,
            PreparedLexicalSemanticPurpose::EquivalentEquality,
            0,
            1,
            None,
            1,
        )
        .unwrap(),
        PreparedLexicalSemanticResult::Equality(true)
    );

    workspace.clear();
    roots.truncate(2);
    assert_eq!(
        try_finish_map_update_semantic_pair_for_test(
            &owner,
            &domain.lease,
            &capability,
            57,
            &mut workspace,
            &mut roots,
            PreparedLexicalSemanticPurpose::ArithmeticOrder,
            0,
            1,
            None,
            1,
        )
        .unwrap(),
        PreparedLexicalSemanticResult::Ordering(core::cmp::Ordering::Equal)
    );

    workspace.clear();
    roots.truncate(2);
    assert_eq!(
        try_finish_map_update_semantic_pair_for_test(
            &owner,
            &domain.lease,
            &capability,
            57,
            &mut workspace,
            &mut roots,
            PreparedLexicalSemanticPurpose::TotalOrder,
            0,
            1,
            None,
            1,
        )
        .unwrap(),
        PreparedLexicalSemanticResult::Ordering(core::cmp::Ordering::Equal)
    );

    workspace.clear();
    roots.truncate(2);
    assert_eq!(
        try_finish_map_update_semantic_pair_for_test(
            &owner,
            &domain.lease,
            &capability,
            57,
            &mut workspace,
            &mut roots,
            PreparedLexicalSemanticPurpose::FlatMapKeyOrder,
            0,
            1,
            None,
            1,
        )
        .unwrap(),
        PreparedLexicalSemanticResult::Ordering(core::cmp::Ordering::Equal)
    );

    owner.close();
}

#[test]
fn map_update_ordered_hybrid_rejects_a_cross_side_duplicate_key() {
    let domain = Domain::new();
    let qualification = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&EtfTerm::Nil)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let capability = qualification.lexical_semantic_capability();
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(ResidentDescriptorInput::MapOrigin(
                    ResidentMapOriginDescriptor::new([
                        ExecutionWord::small(1).unwrap(),
                        ExecutionWord::small(99).unwrap(),
                    ]),
                )),
                Some(ResidentDescriptorInput::FlatMap(
                    ResidentFlatMapDescriptor::new(
                        2,
                        FlatMapPhysicalOrder::CanonicalAtBuild,
                        vec![
                            ExecutionWord::small(0).unwrap(),
                            ExecutionWord::small(0).unwrap(),
                            ExecutionWord::small(1).unwrap(),
                            ExecutionWord::small(10).unwrap(),
                        ]
                        .into_boxed_slice(),
                    )
                    .unwrap(),
                )),
            ]
            .into_boxed_slice(),
            hamt_descriptors: vec![hybrid_hamt_descriptor_for_origin_pair(&domain, 2, 1, 1)]
                .into_boxed_slice(),
            descriptor_capacity: 3,
        },
    )
    .unwrap();
    let mut roots = vec![external_word(3), external_word(2)];
    let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
    let result = try_finish_map_update_semantic_pair_for_test(
        &owner,
        &domain.lease,
        &capability,
        58,
        &mut workspace,
        &mut roots,
        PreparedLexicalSemanticPurpose::TotalOrder,
        0,
        1,
        None,
        1,
    );
    assert!(
        result.is_err(),
        "duplicate result {result:?}, schedule {:?}",
        workspace
            .hybrid_schedules
            .first()
            .map(|schedule| (schedule.state, schedule.entries.clone()))
    );
    let failure = result.unwrap_err();
    assert_eq!(
        failure.rejection,
        PreparedMapUpdateCandidateSemanticRejection::Plan(
            PreparedMapUpdateSemanticPlanRejection::SourceChanged,
        )
    );
    assert!(workspace.is_clear());
    owner.close();
}

#[test]
fn map_update_ordered_hybrid_schedules_terminate_a_mutual_cycle() {
    let domain = Domain::new();
    let qualification = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&EtfTerm::Nil)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let capability = qualification.lexical_semantic_capability();
    let finite_key_store = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domain.vm.clone(),
            vec![
                (persistent_small(0), persistent_small(0)),
                (persistent_small(1), persistent_small(1)),
            ],
        )
        .unwrap(),
    );
    let finite_key = PersistentRoot::from_nested_store_edge(
        PersistentNestedStoreEdge::from_shared(finite_key_store),
    );
    let store = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domain.vm.clone(),
            vec![(finite_key, persistent_small(10))],
        )
        .unwrap(),
    );
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(ResidentDescriptorInput::MapOrigin(
                    ResidentMapOriginDescriptor::new([
                        external_word(4),
                        ExecutionWord::small(99).unwrap(),
                    ]),
                )),
                Some(ResidentDescriptorInput::MapOrigin(
                    ResidentMapOriginDescriptor::new([
                        external_word(3),
                        ExecutionWord::small(99).unwrap(),
                    ]),
                )),
            ]
            .into_boxed_slice(),
            hamt_descriptors: vec![
                hybrid_hamt_descriptor_for_store_origin_hash(Arc::clone(&store), 2, 1, 17),
                hybrid_hamt_descriptor_for_store_origin_hash(store, 3, 2, 19),
            ]
            .into_boxed_slice(),
            descriptor_capacity: 4,
        },
    )
    .unwrap();
    let mut roots = vec![external_word(3), external_word(4)];
    let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
    let mut saw_nested_requester = false;
    let failure = try_finish_map_update_semantic_pair_for_test(
        &owner,
        &domain.lease,
        &capability,
        59,
        &mut workspace,
        &mut roots,
        PreparedLexicalSemanticPurpose::ExactEquality,
        0,
        1,
        Some(&mut saw_nested_requester),
        1,
    )
    .unwrap_err();
    assert_eq!(
        failure.rejection,
        PreparedMapUpdateCandidateSemanticRejection::Semantic(
            PreparedLexicalSemanticWorkspaceRejection::CyclicSemanticSource,
        )
    );
    assert!(saw_nested_requester);
    assert!(workspace.is_clear());
    owner.close();
}

#[test]
fn map_update_ordered_hybrid_schedules_share_one_dag_child() {
    let domain = Domain::new();
    let qualification = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&EtfTerm::Nil)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let capability = qualification.lexical_semantic_capability();
    let finite_key_store = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domain.vm.clone(),
            vec![
                (persistent_small(2), persistent_small(2)),
                (persistent_small(3), persistent_small(3)),
            ],
        )
        .unwrap(),
    );
    let finite_key = PersistentRoot::from_nested_store_edge(
        PersistentNestedStoreEdge::from_shared(finite_key_store),
    );
    let parent_store = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domain.vm.clone(),
            vec![(finite_key, persistent_small(10))],
        )
        .unwrap(),
    );
    let child_store = persistent_store(&domain);
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(ResidentDescriptorInput::MapOrigin(
                    ResidentMapOriginDescriptor::new([
                        ExecutionWord::small(0).unwrap(),
                        ExecutionWord::small(0).unwrap(),
                    ]),
                )),
                Some(ResidentDescriptorInput::MapOrigin(
                    ResidentMapOriginDescriptor::new([
                        external_word(4),
                        ExecutionWord::small(99).unwrap(),
                    ]),
                )),
                Some(ResidentDescriptorInput::MapOrigin(
                    ResidentMapOriginDescriptor::new([
                        external_word(4),
                        ExecutionWord::small(99).unwrap(),
                    ]),
                )),
            ]
            .into_boxed_slice(),
            hamt_descriptors: vec![
                hybrid_hamt_descriptor_for_store_origin_hash(child_store, 3, 1, 17),
                hybrid_hamt_descriptor_for_store_origin_hash(Arc::clone(&parent_store), 4, 2, 19),
                hybrid_hamt_descriptor_for_store_origin_hash(parent_store, 5, 3, 23),
            ]
            .into_boxed_slice(),
            descriptor_capacity: 6,
        },
    )
    .unwrap();
    let mut roots = vec![external_word(5), external_word(6), external_word(4)];
    let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
    let mut saw_nested_requester = false;
    assert_eq!(
        try_finish_map_update_semantic_pair_for_test(
            &owner,
            &domain.lease,
            &capability,
            60,
            &mut workspace,
            &mut roots,
            PreparedLexicalSemanticPurpose::ExactEquality,
            0,
            1,
            Some(&mut saw_nested_requester),
            1,
        )
        .unwrap(),
        PreparedLexicalSemanticResult::Equality(true)
    );
    assert!(saw_nested_requester);
    assert_eq!(
        workspace.hybrid_schedules.len(),
        3,
        "DAG schedules {:?}",
        workspace
            .hybrid_schedules
            .iter()
            .map(|schedule| (schedule.parent_role, schedule.requester))
            .collect::<Vec<_>>()
    );
    assert!(
        workspace.hybrid_schedules.iter().all(|schedule| {
            schedule.state == PreparedMapUpdateHybridScheduleState::ReadyOrdered
        })
    );
    owner.close();
}

#[test]
fn map_update_activated_hash_survives_gc_without_a_resident_role() {
    let domain = Domain::new();
    let literal = EtfTerm::Tuple(vec![
        EtfTerm::BigInt(erly_etf::BigInt {
            sign: erly_etf::Sign::Positive,
            digits: (0_u8..=96).collect(),
        }),
        EtfTerm::List {
            elements: (0..32).map(EtfTerm::SmallInteger).collect(),
            tail: Box::new(EtfTerm::Nil),
        },
    ]);
    let qualification = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&literal)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let capability = qualification.lexical_semantic_capability();
    let selected = qualification
        .select_role(&qualification.roles()[0])
        .unwrap();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
    let resume = |owner: &RegionSetOwner,
                  workspace: &mut PreparedMapUpdateCandidateSemanticWorkspace| {
        selected
            .with_term_ref(|operand| {
                owner.start_or_resume_map_update_activated_hash(
                    &domain.lease,
                    44,
                    9_999,
                    workspace,
                    &capability,
                    &operand,
                    1,
                )
            })
            .unwrap()
    };
    assert!(matches!(
        resume(&owner, &mut workspace).unwrap(),
        PreparedMapUpdateCandidateSemanticProgress::NeedHashCapacity {
            work_charged: 0,
            ..
        }
    ));
    workspace.try_reserve_pending_hash_capacity().unwrap();
    loop {
        match resume(&owner, &mut workspace).unwrap() {
            PreparedMapUpdateCandidateSemanticProgress::Pending { work_charged: 1 } => break,
            PreparedMapUpdateCandidateSemanticProgress::NeedHashCapacity {
                work_charged: 0,
                ..
            } => workspace.try_reserve_pending_hash_capacity().unwrap(),
            other => panic!("activated hash setup returned {other:?}"),
        }
    }
    let tasks = workspace.semantic.hash_tasks.clone();
    let seen = workspace.semantic.hash_seen.clone();
    let scalar = workspace.semantic.scalar_cursor;
    let mut roots = Vec::new();
    owner
        .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Full, &mut roots)
        .unwrap();
    owner
        .refresh_map_update_candidate_semantics_after_collection(
            &domain.lease,
            44,
            &mut workspace,
            &roots,
            &[],
        )
        .unwrap();
    assert_eq!(workspace.semantic.hash_tasks, tasks);
    assert_eq!(workspace.semantic.hash_seen, seen);
    assert_eq!(workspace.semantic.scalar_cursor, scalar);
    let actual = loop {
        match resume(&owner, &mut workspace).unwrap() {
            PreparedMapUpdateCandidateSemanticProgress::Pending { work_charged: 1 } => {}
            PreparedMapUpdateCandidateSemanticProgress::NeedHashCapacity {
                work_charged: 0,
                ..
            } => workspace.try_reserve_pending_hash_capacity().unwrap(),
            PreparedMapUpdateCandidateSemanticProgress::ReadyHash { hash, .. } => break hash,
            other => panic!("activated rooted hash returned {other:?}"),
        }
    };
    let expected = selected
        .with_term_ref(|term| {
            crate::execution_word::persistent_map_store::semantic_hash_with(&term)
                .unwrap()
                .0
        })
        .unwrap();
    assert_eq!(actual, expected);
    owner.close();
}

#[test]
fn map_update_rooted_hash_streams_one_hybrid_overlay_transactionally() {
    let domain = Domain::new();
    let qualification = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&EtfTerm::Nil)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let capability = qualification.lexical_semantic_capability();
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![Some(ResidentDescriptorInput::MapOrigin(
                ResidentMapOriginDescriptor::new([
                    ExecutionWord::small(8).unwrap(),
                    ExecutionWord::small(80).unwrap(),
                ]),
            ))]
            .into_boxed_slice(),
            hamt_descriptors: vec![hybrid_hamt_descriptor_for_origin(&domain, 1, 1)]
                .into_boxed_slice(),
            descriptor_capacity: 2,
        },
    )
    .unwrap();
    let mut roots = vec![external_word(2)];
    let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
    let mut schedule_need_seen = false;
    let mut field_needs = 0_usize;
    let hash = loop {
        let progress = owner
            .start_or_resume_map_update_rooted_hash(
                &domain.lease,
                43,
                0,
                PreparedMapUpdateResidentRootSet::new(&roots, &[]),
                &mut workspace,
                &capability,
                1,
            )
            .unwrap();
        match progress {
            PreparedMapUpdateCandidateSemanticProgress::Pending { work_charged } => {
                assert_eq!(work_charged, 1);
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedHashCapacity {
                work_charged, ..
            } => {
                assert_eq!(work_charged, 0);
                workspace.try_reserve_pending_hash_capacity().unwrap();
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedBindingCapacity {
                work_charged,
                ..
            } => {
                assert_eq!(work_charged, 0);
                workspace.try_reserve_pending_binding_capacity().unwrap();
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedResidentIdentityCapacity {
                work_charged,
            } => {
                assert_eq!(work_charged, 0);
                workspace
                    .try_reserve_pending_resident_identity_capacity()
                    .unwrap();
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedHybridScheduleCapacity {
                work_charged,
            } => {
                assert_eq!(work_charged, 0);
                assert!(!schedule_need_seen);
                let repeated = owner
                    .start_or_resume_map_update_rooted_hash(
                        &domain.lease,
                        43,
                        0,
                        PreparedMapUpdateResidentRootSet::new(&roots, &[]),
                        &mut workspace,
                        &capability,
                        1,
                    )
                    .unwrap();
                assert!(matches!(
                    repeated,
                    PreparedMapUpdateCandidateSemanticProgress::NeedHybridScheduleCapacity {
                        work_charged: 0,
                    }
                ));
                workspace
                    .try_reserve_pending_hybrid_schedule_capacity()
                    .unwrap();
                schedule_need_seen = true;
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRoot {
                work_charged,
                need,
            } => {
                assert_eq!(work_charged, 0);
                assert_eq!(need.source_role(), 0);
                let repeated = owner
                    .start_or_resume_map_update_rooted_hash(
                        &domain.lease,
                        43,
                        0,
                        PreparedMapUpdateResidentRootSet::new(&roots, &[]),
                        &mut workspace,
                        &capability,
                        1,
                    )
                    .unwrap();
                let PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRoot {
                    work_charged: repeated_work,
                    need: repeated_need,
                } = repeated
                else {
                    panic!("an unfulfilled Hybrid field need must repeat")
                };
                assert_eq!(repeated_work, 0);
                assert!(repeated_need.matches(&need));
                if field_needs == 0 {
                    let hash_tasks = workspace.semantic.hash_tasks.clone();
                    let hash_seen = workspace.semantic.hash_seen.clone();
                    let hash_returned = workspace.semantic.hash_returned;
                    let scalar_cursor = workspace.semantic.scalar_cursor;
                    let schedule_state = workspace.hybrid_schedules[0].state;
                    let schedule_entries = workspace.hybrid_schedules[0].entries.clone();
                    let old_origins =
                        Arc::clone(&owner.map_update_hamt_descriptor(roots[0]).unwrap().origins);
                    let lineage = Arc::clone(old_origins.lineage.as_ref().unwrap());
                    owner
                        .compact_stopped_roots(
                            &domain.lease,
                            RegionSetCollectionKind::Full,
                            &mut roots,
                        )
                        .unwrap();
                    let rewritten = owner.map_update_hamt_descriptor(roots[0]).unwrap();
                    assert!(!Arc::ptr_eq(&old_origins, &rewritten.origins));
                    assert!(Arc::ptr_eq(
                        &lineage,
                        rewritten.origins.lineage.as_ref().unwrap(),
                    ));
                    owner
                        .refresh_map_update_candidate_semantics_after_collection(
                            &domain.lease,
                            43,
                            &mut workspace,
                            &roots,
                            &[],
                        )
                        .unwrap();
                    assert_eq!(workspace.semantic.hash_tasks, hash_tasks);
                    assert_eq!(workspace.semantic.hash_seen, hash_seen);
                    assert_eq!(workspace.semantic.hash_returned, hash_returned);
                    assert_eq!(workspace.semantic.scalar_cursor, scalar_cursor);
                    assert_eq!(workspace.hybrid_schedules[0].state, schedule_state);
                    assert_eq!(workspace.hybrid_schedules[0].entries, schedule_entries);
                    assert!(workspace.expects_resident_semantic_root(&need));
                }
                let mut child = ExecutionWord::nil();
                owner
                    .fulfill_map_update_resident_semantic_root(
                        &domain.lease,
                        roots[need.source_role()],
                        43,
                        need.source_role(),
                        &need,
                        &mut child,
                    )
                    .unwrap();
                let role = roots.len();
                roots.push(child);
                workspace.bind_resident_semantic_root(&need, role).unwrap();
                field_needs += 1;
            }
            PreparedMapUpdateCandidateSemanticProgress::ReadyHash { work_charged, hash } => {
                assert!(work_charged <= 1);
                break hash;
            }
            other => panic!("Hybrid rooted hash returned {other:?}"),
        }
    };
    assert_ne!(hash, 0);
    assert!(schedule_need_seen);
    assert_eq!(field_needs, 2);
    let schedule = &workspace.hybrid_schedules[0];
    assert_eq!(schedule.parent_role, 0);
    assert_eq!(
        schedule.state,
        PreparedMapUpdateHybridScheduleState::ReadyUnordered
    );
    assert_eq!(schedule.entries.len(), 2);
    assert!(matches!(
        schedule.entries[0],
        PreparedMapUpdateHybridScheduleEntry {
            checkpoint: PreparedMapUpdateHybridEntryCheckpoint::Base(_),
            key_role: None,
            value_role: None,
        }
    ));
    assert!(matches!(
        schedule.entries[1],
        PreparedMapUpdateHybridScheduleEntry {
            checkpoint: PreparedMapUpdateHybridEntryCheckpoint::Overlay(_),
            key_role: Some(1),
            value_role: Some(2),
        }
    ));
    owner.close();
}

#[test]
fn map_update_hybrid_schedule_tracks_overlay_finality_once_per_entry() {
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

    let token = |slot, offset| ResidentMapOriginToken {
        word: ExecutionWord::external(ExternalKind::Boxed, slot, offset).unwrap(),
        generation: DescriptorSlotGeneration::INITIAL,
    };
    let mut overlay = ResidentMapOriginOverlay::empty();
    for (hash, slot) in [(11, 1), (12, 2)] {
        overlay = match overlay.map.insert(
            MapKeyHash64::from_raw(hash),
            token(slot, ResidentMapOriginDescriptor::KEY_OFFSET),
            token(slot, ResidentMapOriginDescriptor::VALUE_OFFSET),
            InsertPolicy::Put,
            &TokenSemantics,
            &mut (),
            &TokenIdentity,
        ) {
            Ok(mutation) => ResidentMapOriginOverlay::hybrid_for_test(mutation.map),
            Err(_) => panic!("a distinct Hybrid overlay entry must insert"),
        };
    }
    let domain = Domain::new();
    let store = persistent_store(&domain);
    let forest = Arc::new(PersistentSemanticForest::from_store(Arc::clone(&store)).unwrap());
    let descriptor = HamtDescriptor::relocated(
        store,
        HamtSemanticAuthority::Hybrid {
            plan: Arc::clone(forest.semantic_plan()),
        },
        Arc::new(overlay),
        BinaryLeaseGeneration::Young,
    );
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(ResidentDescriptorInput::MapOrigin(
                    ResidentMapOriginDescriptor::new([
                        ExecutionWord::small(8).unwrap(),
                        ExecutionWord::small(80).unwrap(),
                    ]),
                )),
                Some(ResidentDescriptorInput::MapOrigin(
                    ResidentMapOriginDescriptor::new([
                        ExecutionWord::small(9).unwrap(),
                        ExecutionWord::small(90).unwrap(),
                    ]),
                )),
            ]
            .into_boxed_slice(),
            hamt_descriptors: vec![FreshHamtDescriptorInput {
                slot_index: 2,
                descriptor: Some(descriptor),
            }]
            .into_boxed_slice(),
            descriptor_capacity: 3,
        },
    )
    .unwrap();
    let mut roots = vec![external_word(3)];
    let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
    assert!(matches!(
        workspace
            .step_hybrid_schedule(
                &owner,
                PreparedMapUpdateResidentRootSet::new(&roots, &[]),
                0,
                PreparedMapUpdateHybridScheduleMode::UnorderedHash,
                PreparedMapUpdateSemanticTaskTarget::Main,
            )
            .unwrap(),
        PreparedHybridScheduleStep::NeedCapacity
    ));
    workspace
        .try_reserve_pending_hybrid_schedule_capacity()
        .unwrap();
    assert!(matches!(
        workspace
            .step_hybrid_schedule(
                &owner,
                PreparedMapUpdateResidentRootSet::new(&roots, &[]),
                0,
                PreparedMapUpdateHybridScheduleMode::UnorderedHash,
                PreparedMapUpdateSemanticTaskTarget::Main,
            )
            .unwrap(),
        PreparedHybridScheduleStep::Advanced
    ));
    let discover_base = workspace.hybrid_schedules[0].state;
    let discover_base_entries = workspace.hybrid_schedules[0].entries.len();
    let old_origins = Arc::clone(&owner.map_update_hamt_descriptor(roots[0]).unwrap().origins);
    let lineage = Arc::clone(old_origins.lineage.as_ref().unwrap());
    owner
        .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Full, &mut roots)
        .unwrap();
    let rewritten = owner.map_update_hamt_descriptor(roots[0]).unwrap();
    assert!(!Arc::ptr_eq(&old_origins, &rewritten.origins));
    assert!(Arc::ptr_eq(
        &lineage,
        rewritten.origins.lineage.as_ref().unwrap(),
    ));
    owner
        .refresh_map_update_candidate_semantics_after_collection(
            &domain.lease,
            43,
            &mut workspace,
            &roots,
            &[],
        )
        .unwrap();
    assert_eq!(workspace.hybrid_schedules[0].state, discover_base);
    assert_eq!(
        workspace.hybrid_schedules[0].entries.len(),
        discover_base_entries
    );
    assert!(matches!(
        workspace
            .step_hybrid_schedule(
                &owner,
                PreparedMapUpdateResidentRootSet::new(&roots, &[]),
                0,
                PreparedMapUpdateHybridScheduleMode::UnorderedHash,
                PreparedMapUpdateSemanticTaskTarget::Main,
            )
            .unwrap(),
        PreparedHybridScheduleStep::Advanced
    ));
    assert!(matches!(
        workspace.hybrid_schedules[0].state,
        PreparedMapUpdateHybridScheduleState::DiscoverOverlay {
            next: Some(_),
            visited: 1,
        }
    ));
    let discover_overlay = workspace.hybrid_schedules[0].state;
    let discover_overlay_entries = workspace.hybrid_schedules[0].entries.len();
    owner
        .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Full, &mut roots)
        .unwrap();
    owner
        .refresh_map_update_candidate_semantics_after_collection(
            &domain.lease,
            43,
            &mut workspace,
            &roots,
            &[],
        )
        .unwrap();
    assert_eq!(workspace.hybrid_schedules[0].state, discover_overlay);
    assert_eq!(
        workspace.hybrid_schedules[0].entries.len(),
        discover_overlay_entries
    );
    assert!(matches!(
        workspace
            .step_hybrid_schedule(
                &owner,
                PreparedMapUpdateResidentRootSet::new(&roots, &[]),
                0,
                PreparedMapUpdateHybridScheduleMode::UnorderedHash,
                PreparedMapUpdateSemanticTaskTarget::Main,
            )
            .unwrap(),
        PreparedHybridScheduleStep::Advanced
    ));
    assert!(matches!(
        workspace.hybrid_schedules[0].state,
        PreparedMapUpdateHybridScheduleState::DiscoverOverlay {
            next: None,
            visited: 2,
        }
    ));
    assert!(matches!(
        workspace
            .step_hybrid_schedule(
                &owner,
                PreparedMapUpdateResidentRootSet::new(&roots, &[]),
                0,
                PreparedMapUpdateHybridScheduleMode::UnorderedHash,
                PreparedMapUpdateSemanticTaskTarget::Main,
            )
            .unwrap(),
        PreparedHybridScheduleStep::Ready
    ));
    assert_eq!(workspace.hybrid_schedules[0].entries.len(), 3);
    let ready = workspace.hybrid_schedules[0].state;
    owner
        .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Full, &mut roots)
        .unwrap();
    owner
        .refresh_map_update_candidate_semantics_after_collection(
            &domain.lease,
            43,
            &mut workspace,
            &roots,
            &[],
        )
        .unwrap();
    assert_eq!(workspace.hybrid_schedules[0].state, ready);
    assert_eq!(workspace.hybrid_schedules[0].entries.len(), 3);
    owner.close();
}

#[test]
fn fixed_ac_tab_atom_key_hash_matches_activated_lexical_hash() {
    let domain = Domain::new();
    let names = [
        Atom::known("env"),
        Atom::known("kernel"),
        Atom::known("connect_all"),
    ];
    let literal = EtfTerm::Tuple(names.iter().cloned().map(EtfTerm::Atom).collect());
    let activated = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&literal)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let selected = activated.select_role(&activated.roles()[0]).unwrap();
    let capability = activated.lexical_semantic_capability();
    let owner = RegionSetOwner::new_empty(&domain.lease).unwrap();
    let mut workspace = PreparedLexicalSemanticWorkspace::new();
    let lexical = loop {
        let progress = selected
            .with_term_ref(|term| {
                owner.start_or_resume_lexical_semantic_hash(
                    &mut workspace,
                    &capability,
                    PreparedLexicalSemanticOperandRef::Activated(&term),
                    1,
                )
            })
            .unwrap()
            .unwrap();
        match progress {
            PreparedLexicalSemanticWorkspaceProgress::Pending { .. } => {}
            PreparedLexicalSemanticWorkspaceProgress::NeedCapacity { .. } => {
                workspace.try_reserve_pending_hash_capacity().unwrap();
            }
            PreparedLexicalSemanticWorkspaceProgress::Ready {
                result: PreparedLexicalSemanticResult::Hash(hash),
                ..
            } => break hash,
            other => panic!("activated exact hash returned {other:?}"),
        }
    };
    assert_eq!(
        lexical,
        crate::exact_hash_atom_tuple3([&names[0], &names[1], &names[2]])
    );
    owner.close();

    for (right, charge) in [
        (Atom::known("kernel"), 11),
        (Atom::from_utf8(&[b'z'; 193]).unwrap(), 14),
    ] {
        let left = Atom::known("sticky");
        let pair_owner = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young: FreshDirectInput {
                    words: vec![
                        ObjectStorageWord::header(ObjectKind::Tuple, 2).unwrap(),
                        ObjectStorageWord::execution(
                            ExecutionWord::atom(atom_registry::intern_atom(&left).index()).unwrap(),
                        ),
                        ObjectStorageWord::execution(
                            ExecutionWord::atom(atom_registry::intern_atom(&right).index())
                                .unwrap(),
                        ),
                    ]
                    .into_boxed_slice(),
                    starts: vec![
                        DirectStartShape::Boxed,
                        DirectStartShape::Interior,
                        DirectStartShape::Interior,
                    ]
                    .into_boxed_slice(),
                    capacity: 3,
                },
                old: FreshDirectInput::empty(),
                resident_descriptors: Box::new([]),
                hamt_descriptors: Box::new([]),
                descriptor_capacity: 0,
            },
        )
        .unwrap();
        let word = LiveB5Source::open(&pair_owner)
            .unwrap()
            .direct_root_word(DirectSpace::Young, 0)
            .unwrap();
        let before = owner_projection_state(&pair_owner);
        let fast = pair_owner
            .with_owner_term_ref(word, |term| {
                assert_eq!(term.try_exact_hash_atom_pair(charge - 1).unwrap(), None);
                term.try_exact_hash_atom_pair(charge).unwrap().unwrap()
            })
            .unwrap();
        let mut workspace = PreparedLexicalSemanticWorkspace::new();
        let mut charged = 0;
        let normal = loop {
            match pair_owner
                .start_or_resume_lexical_semantic_hash(
                    &mut workspace,
                    &capability,
                    PreparedLexicalSemanticOperandRef::Resident(word),
                    1,
                )
                .unwrap()
            {
                PreparedLexicalSemanticWorkspaceProgress::Pending { work_charged } => {
                    charged += work_charged
                }
                PreparedLexicalSemanticWorkspaceProgress::NeedCapacity { work_charged, .. } => {
                    charged += work_charged;
                    workspace.try_reserve_pending_hash_capacity().unwrap();
                }
                PreparedLexicalSemanticWorkspaceProgress::Ready {
                    work_charged,
                    result: PreparedLexicalSemanticResult::Hash(hash),
                } => {
                    charged += work_charged;
                    break hash;
                }
                other => panic!("pair hash returned {other:?}"),
            }
        };
        assert_eq!(fast, (normal, charged));
        assert_eq!(charged, charge);
        assert_eq!(owner_projection_state(&pair_owner), before);
        pair_owner.close();
    }
}

#[test]
fn operand_local_exact_hash_matches_store_stream_and_repeats_capacity_need() {
    assert_eq!(
        validate_lexical_hash_object_arity(PreparedLexicalSemanticHashHeader::Map(2), 3,),
        Err(PreparedLexicalSemanticWorkspaceRejection::OwnerStorageMalformed),
        "a malformed map field count must never enter pair folding"
    );

    fn finish_resident(
        owner: &RegionSetOwner,
        capability: &crate::ActivatedModuleLiteralSemanticCapability<'_>,
        word: ExecutionWord,
        workspace: &mut PreparedLexicalSemanticWorkspace,
    ) -> u64 {
        loop {
            match owner
                .start_or_resume_lexical_semantic_hash(
                    workspace,
                    capability,
                    PreparedLexicalSemanticOperandRef::Resident(word),
                    1,
                )
                .unwrap()
            {
                PreparedLexicalSemanticWorkspaceProgress::Pending { work_charged } => {
                    assert_eq!(work_charged, 1);
                }
                PreparedLexicalSemanticWorkspaceProgress::NeedCapacity { work_charged, .. } => {
                    assert_eq!(work_charged, 0);
                    workspace.try_reserve_pending_hash_capacity().unwrap();
                }
                PreparedLexicalSemanticWorkspaceProgress::Ready {
                    result: PreparedLexicalSemanticResult::Hash(hash),
                    ..
                } => return hash,
                other => panic!("exact hash returned {other:?}"),
            }
        }
    }

    let domain = Domain::new();
    let qualification = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&EtfTerm::Nil)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let capability = qualification.lexical_semantic_capability();
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(big_int(
                    ResidentBigIntSign::Positive,
                    &[0x0123_4567_89ab_cdef, 0xfedc_ba98_7654_3210, 7],
                )),
                Some(ResidentDescriptorInput::FlatMap(
                    ResidentFlatMapDescriptor::new(
                        2,
                        FlatMapPhysicalOrder::CanonicalAtBuild,
                        vec![
                            ExecutionWord::small(1).unwrap(),
                            external_word(1),
                            ExecutionWord::small(10).unwrap(),
                            ExecutionWord::nil(),
                        ]
                        .into_boxed_slice(),
                    )
                    .unwrap(),
                )),
            ]
            .into_boxed_slice(),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 2,
        },
    )
    .unwrap();
    let map = external_word(2);
    let mut workspace = PreparedLexicalSemanticWorkspace::new();
    let first = owner
        .start_or_resume_lexical_semantic_hash(
            &mut workspace,
            &capability,
            PreparedLexicalSemanticOperandRef::Resident(map),
            1,
        )
        .unwrap();
    assert_eq!(
        first,
        PreparedLexicalSemanticWorkspaceProgress::NeedCapacity {
            work_charged: 0,
            required_tasks: 1,
            required_seen: 0,
        }
    );
    assert_eq!(
        owner
            .start_or_resume_lexical_semantic_hash(
                &mut workspace,
                &capability,
                PreparedLexicalSemanticOperandRef::Resident(map),
                1,
            )
            .unwrap(),
        first,
        "an unacknowledged hash capacity need must repeat unchanged"
    );
    workspace.try_reserve_pending_hash_capacity().unwrap();
    let actual = finish_resident(&owner, &capability, map, &mut workspace);
    let expected = owner
        .with_owner_term_ref(map, |term| term.exact_hash().unwrap())
        .unwrap();
    assert_eq!(actual, expected);

    let long_atom = Atom::from_utf8(&[b'z'; 193]).unwrap();
    let literal = EtfTerm::Tuple(vec![
        EtfTerm::Atom(long_atom),
        EtfTerm::BigInt(erly_etf::BigInt {
            sign: erly_etf::Sign::Negative,
            digits: vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 1],
        }),
        EtfTerm::Binary(Vec::new()),
        EtfTerm::Map(
            (0..33)
                .map(|value| (EtfTerm::SmallInteger(value), EtfTerm::SmallInteger(value)))
                .collect(),
        ),
    ]);
    let activated = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&literal)],
            crate::ModuleLiteralActivationIdentity::new(
                NonZeroU64::new(1).unwrap(),
                NonZeroU64::new(2).unwrap(),
            ),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let selected = activated.select_role(&activated.roles()[0]).unwrap();
    let activated_capability = activated.lexical_semantic_capability();
    let mut workspace = PreparedLexicalSemanticWorkspace::new();
    let actual = loop {
        let progress = selected
            .with_term_ref(|term| {
                owner.start_or_resume_lexical_semantic_hash(
                    &mut workspace,
                    &activated_capability,
                    PreparedLexicalSemanticOperandRef::Activated(&term),
                    1,
                )
            })
            .unwrap()
            .unwrap();
        match progress {
            PreparedLexicalSemanticWorkspaceProgress::Pending { work_charged } => {
                assert_eq!(work_charged, 1);
            }
            PreparedLexicalSemanticWorkspaceProgress::NeedCapacity { work_charged, .. } => {
                assert_eq!(work_charged, 0);
                workspace.try_reserve_pending_hash_capacity().unwrap();
            }
            PreparedLexicalSemanticWorkspaceProgress::Ready {
                result: PreparedLexicalSemanticResult::Hash(hash),
                ..
            } => break hash,
            other => panic!("activated exact hash returned {other:?}"),
        }
    };
    let expected = selected
        .with_term_ref(|term| {
            crate::execution_word::persistent_map_store::semantic_hash_with(&term)
                .unwrap()
                .0
        })
        .unwrap();
    assert_eq!(actual, expected);

    let mut publication_workspace = PreparedLexicalSemanticWorkspace::new();
    publication_workspace
        .try_reserve_hash_capacity(1, 0)
        .unwrap();
    loop {
        match owner
            .start_or_resume_lexical_semantic_hash(
                &mut publication_workspace,
                &capability,
                PreparedLexicalSemanticOperandRef::Resident(map),
                1,
            )
            .unwrap()
        {
            PreparedLexicalSemanticWorkspaceProgress::Pending { .. } => {}
            PreparedLexicalSemanticWorkspaceProgress::NeedCapacity { .. } => break,
            other => panic!("expected an active hash capacity need, got {other:?}"),
        }
    }
    owner.advance_scope_epoch_for_test(&domain.lease).unwrap();
    assert_eq!(
        owner.start_or_resume_lexical_semantic_hash(
            &mut publication_workspace,
            &capability,
            PreparedLexicalSemanticOperandRef::Resident(map),
            1,
        ),
        Err(PreparedLexicalSemanticWorkspaceFailure {
            rejection: PreparedLexicalSemanticWorkspaceRejection::PublicationChanged,
            work_charged: 0,
        }),
        "an active capacity need cannot bypass publication revalidation"
    );
    owner.close();

    let malformed = RegionSetOwner::build(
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
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 1,
        },
    )
    .unwrap();
    let mut malformed_workspace = PreparedLexicalSemanticWorkspace::new();
    malformed_workspace.try_reserve_hash_capacity(1, 1).unwrap();
    loop {
        match malformed.start_or_resume_lexical_semantic_hash(
            &mut malformed_workspace,
            &capability,
            PreparedLexicalSemanticOperandRef::Resident(external_word(1)),
            1,
        ) {
            Ok(PreparedLexicalSemanticWorkspaceProgress::Pending { work_charged: 1 }) => {}
            Err(failure) => {
                assert_eq!(
                    failure,
                    PreparedLexicalSemanticWorkspaceFailure {
                        rejection: PreparedLexicalSemanticWorkspaceRejection::OwnerStorageMalformed,
                        work_charged: 1,
                    },
                    "the rejecting semantic step is charged exactly once"
                );
                break;
            }
            other => panic!("malformed hash returned {other:?}"),
        }
    }
    malformed.close();
}

#[test]
fn operand_local_equivalent_equality_coerces_values_but_not_map_keys() {
    fn activate(
        domain: &Domain,
        literal: &EtfTerm,
        generation: u64,
    ) -> crate::ActivatedModuleLiteralCohort {
        domain
            .lease
            .activate_module_literal_image(
                &[ModuleLiteralInput::etf(literal)],
                crate::ModuleLiteralActivationIdentity::new(
                    NonZeroU64::new(1).unwrap(),
                    NonZeroU64::new(generation).unwrap(),
                ),
                |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
            )
            .unwrap()
    }

    fn finish(
        owner: &RegionSetOwner,
        resident: ExecutionWord,
        cohort: &crate::ActivatedModuleLiteralCohort,
    ) -> bool {
        let mut workspace = PreparedLexicalSemanticWorkspace::new();
        workspace.try_reserve_pair_capacity(16, 8).unwrap();
        loop {
            match resume_activated_equality(
                owner,
                &mut workspace,
                resident,
                cohort,
                PreparedLexicalSemanticPurpose::EquivalentEquality,
                2,
            )
            .unwrap()
            {
                PreparedLexicalSemanticWorkspaceProgress::Pending { .. } => {}
                PreparedLexicalSemanticWorkspaceProgress::NeedCapacity { .. } => {
                    workspace.try_reserve_pending_pair_capacity().unwrap();
                }
                PreparedLexicalSemanticWorkspaceProgress::Ready {
                    result: PreparedLexicalSemanticResult::Equality(equal),
                    ..
                } => return equal,
                PreparedLexicalSemanticWorkspaceProgress::Ready { result, .. } => {
                    panic!("equivalent equality returned {result:?}")
                }
            }
        }
    }

    let domain = Domain::new();
    let float = EtfTerm::Float(erly_etf::EtfFloat::try_from(1.0).unwrap());
    let float_cohort = activate(&domain, &float, 1);
    let empty = RegionSetOwner::build_empty(&domain.lease).unwrap();
    assert!(finish(
        &empty,
        ExecutionWord::small(1).unwrap(),
        &float_cohort,
    ));
    empty.close();

    let resident = ExecutionWord::external(ExternalKind::Boxed, 1, 0).unwrap();
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![Some(ResidentDescriptorInput::FlatMap(
                ResidentFlatMapDescriptor::new(
                    1,
                    FlatMapPhysicalOrder::CanonicalAtBuild,
                    vec![
                        ExecutionWord::small(1).unwrap(),
                        ExecutionWord::small(1).unwrap(),
                    ]
                    .into_boxed_slice(),
                )
                .unwrap(),
            ))]
            .into_boxed_slice(),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 1,
        },
    )
    .unwrap();
    let equal_value = EtfTerm::Map(vec![(EtfTerm::SmallInteger(1), float.clone())]);
    let unlike_key = EtfTerm::Map(vec![(float, EtfTerm::SmallInteger(1))]);
    let equal_value = activate(&domain, &equal_value, 2);
    let unlike_key = activate(&domain, &unlike_key, 3);
    assert!(finish(&owner, resident, &equal_value));
    assert!(!finish(&owner, resident, &unlike_key));
    owner.close();
}

#[test]
fn operand_local_map_membership_is_bounded_exact_and_storage_independent() {
    fn activate(
        domain: &Domain,
        literal: &EtfTerm,
        generation: u64,
    ) -> crate::ActivatedModuleLiteralCohort {
        domain
            .lease
            .activate_module_literal_image(
                &[ModuleLiteralInput::etf(literal)],
                crate::ModuleLiteralActivationIdentity::new(
                    NonZeroU64::new(1).unwrap(),
                    NonZeroU64::new(generation).unwrap(),
                ),
                |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
            )
            .unwrap()
    }

    fn finish_resident_map(
        owner: &RegionSetOwner,
        map: ExecutionWord,
        key: &crate::ActivatedModuleLiteralCohort,
    ) -> (bool, usize) {
        let mut workspace = PreparedLexicalSemanticWorkspace::new();
        workspace.try_reserve_pair_capacity(1, 0).unwrap();
        let mut charged = 0usize;
        loop {
            match resume_activated_equality(
                owner,
                &mut workspace,
                map,
                key,
                PreparedLexicalSemanticPurpose::MapMembership,
                1,
            )
            .unwrap()
            {
                PreparedLexicalSemanticWorkspaceProgress::Pending { work_charged } => {
                    assert_eq!(work_charged, 1);
                    charged += work_charged;
                }
                PreparedLexicalSemanticWorkspaceProgress::NeedCapacity { work_charged, .. } => {
                    assert!(work_charged <= 1);
                    charged += work_charged;
                    workspace.try_reserve_pending_pair_capacity().unwrap();
                }
                PreparedLexicalSemanticWorkspaceProgress::Ready {
                    work_charged,
                    result: PreparedLexicalSemanticResult::Membership(selected),
                } => return (selected.is_some(), charged + work_charged),
                PreparedLexicalSemanticWorkspaceProgress::Ready { result, .. } => {
                    panic!("map membership returned {result:?}")
                }
            }
        }
    }

    fn finish_activated_map(
        owner: &RegionSetOwner,
        map: &crate::ActivatedModuleLiteralCohort,
        key: ExecutionWord,
    ) -> bool {
        let mut workspace = PreparedLexicalSemanticWorkspace::new();
        workspace.try_reserve_pair_capacity(1, 0).unwrap();
        loop {
            let role = map.roles().first().expect("the fixture has one role");
            let selected = map
                .select_role(role)
                .expect("the role belongs to its exact cohort");
            let capability = map.lexical_semantic_capability();
            match selected
                .with_term_ref(|activated_map| {
                    owner.start_or_resume_lexical_semantic_pair(
                        &mut workspace,
                        &capability,
                        PreparedLexicalSemanticPurpose::MapMembership,
                        PreparedLexicalSemanticOperandRef::Activated(&activated_map),
                        PreparedLexicalSemanticOperandRef::Resident(key),
                        1,
                    )
                })
                .expect("the activated map projects through its prepared forest")
                .unwrap()
            {
                PreparedLexicalSemanticWorkspaceProgress::Pending { work_charged } => {
                    assert_eq!(work_charged, 1);
                }
                PreparedLexicalSemanticWorkspaceProgress::NeedCapacity { work_charged, .. } => {
                    assert!(work_charged <= 1);
                    workspace.try_reserve_pending_pair_capacity().unwrap();
                }
                PreparedLexicalSemanticWorkspaceProgress::Ready {
                    result: PreparedLexicalSemanticResult::Membership(selected),
                    ..
                } => return selected.is_some(),
                PreparedLexicalSemanticWorkspaceProgress::Ready { result, .. } => {
                    panic!("map membership returned {result:?}")
                }
            }
        }
    }

    let domain = Domain::new();
    let flat_owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![Some(ResidentDescriptorInput::FlatMap(
                ResidentFlatMapDescriptor::new(
                    2,
                    FlatMapPhysicalOrder::CanonicalAtBuild,
                    vec![
                        ExecutionWord::small(1).unwrap(),
                        ExecutionWord::small(10).unwrap(),
                        ExecutionWord::small(2).unwrap(),
                        ExecutionWord::small(20).unwrap(),
                    ]
                    .into_boxed_slice(),
                )
                .unwrap(),
            ))]
            .into_boxed_slice(),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 1,
        },
    )
    .unwrap();
    let flat = external_word(1);
    let activated_two = activate(&domain, &EtfTerm::SmallInteger(2), 1);
    let activated_float_two = activate(
        &domain,
        &EtfTerm::Float(erly_etf::EtfFloat::try_from(2.0).unwrap()),
        2,
    );
    assert!(finish_resident_map(&flat_owner, flat, &activated_two).0);
    assert!(
        !finish_resident_map(&flat_owner, flat, &activated_float_two).0,
        "map keys use exact equality"
    );
    flat_owner.close();

    let pairs = (0..40)
        .map(|value| (persistent_small(value), persistent_small(value * 10)))
        .collect();
    let store =
        Arc::new(PersistentMapStore::from_hamt_pairs_last_wins(domain.vm.clone(), pairs).unwrap());
    let hamt_owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            hamt_descriptors: vec![hamt_descriptor_for_store(&store, 0)].into_boxed_slice(),
            descriptor_capacity: 1,
        },
    )
    .unwrap();
    let activated_last = activate(&domain, &EtfTerm::SmallInteger(39), 3);
    let activated_missing = activate(&domain, &EtfTerm::SmallInteger(99), 4);
    let (found, found_work) = finish_resident_map(&hamt_owner, external_word(1), &activated_last);
    assert!(found);
    let (missing, missing_work) =
        finish_resident_map(&hamt_owner, external_word(1), &activated_missing);
    assert!(!missing);
    assert!(
        found_work <= 40 * 8,
        "bounded membership charged {found_work}"
    );
    assert!(
        missing_work <= 40 * 8,
        "bounded membership charged {missing_work}"
    );
    hamt_owner.close();

    let activated_flat = activate(
        &domain,
        &EtfTerm::Map(vec![
            (EtfTerm::SmallInteger(4), EtfTerm::SmallInteger(40)),
            (EtfTerm::SmallInteger(7), EtfTerm::SmallInteger(70)),
        ]),
        5,
    );
    let empty = RegionSetOwner::build_empty(&domain.lease).unwrap();
    assert!(finish_activated_map(
        &empty,
        &activated_flat,
        ExecutionWord::small(7).unwrap(),
    ));
    assert!(!finish_activated_map(
        &empty,
        &activated_flat,
        ExecutionWord::small(8).unwrap(),
    ));
    empty.close();
}

#[test]
fn flat_tuple_lookup_keeps_selection_receipt_and_resumes_small_budgets() {
    let domain = Domain::new();
    let qualification = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&EtfTerm::Nil)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let capability = qualification.lexical_semantic_capability();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let tag = builder.atom(Atom::known("b_var"))?;
        let name = builder.small(17)?;
        let candidate = builder.tuple(&[tag, name])?;
        let query = builder.tuple(&[tag, name])?;
        let value = builder.small(83)?;
        let map = builder.canonical_map(
            &[(candidate, value)],
            CanonicalMapBuildBudget::new(1, 1, 100_000, MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES),
        )?;
        let output = builder.tuple(&[map, query])?;
        builder.select_result(output)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let commit = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap();
    let roots = owner
        .with_term_ref(&domain.lease, commit.exported_root, |term| {
            [
                term.tuple_element_word(0).unwrap().unwrap(),
                term.tuple_element_word(1).unwrap().unwrap(),
            ]
        })
        .unwrap();
    for (purpose, budget) in [
        (PreparedLexicalSemanticPurpose::GetMapElements, 64),
        (PreparedLexicalSemanticPurpose::GetMapElements, 1),
        (PreparedLexicalSemanticPurpose::MapMembership, 64),
        (PreparedLexicalSemanticPurpose::MapMembership, 1),
    ] {
        let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
        let mut semantic_roots = Vec::new();
        let mut admitted = 0;
        let mut ready = false;
        for _ in 0..128 {
            use PreparedMapUpdateCandidateSemanticProgress as Progress;
            let progress = owner
                .start_or_resume_map_update_semantic_pair(
                    &domain.lease,
                    91,
                    &mut workspace,
                    PreparedMapUpdateResidentRootSet::new(&roots, &semantic_roots),
                    &capability,
                    purpose,
                    PreparedLexicalSemanticOperandRef::Resident(roots[0]),
                    Some(0),
                    None,
                    PreparedLexicalSemanticOperandRef::Resident(roots[1]),
                    Some(1),
                    None,
                    budget,
                )
                .unwrap();
            match progress {
                Progress::Pending { work_charged } => assert!(work_charged <= budget),
                Progress::NeedPairCapacity { .. } => {
                    workspace.try_reserve_pending_pair_capacity().unwrap()
                }
                Progress::NeedResidentIdentityCapacity { .. } => workspace
                    .try_reserve_pending_resident_identity_capacity()
                    .unwrap(),
                Progress::NeedResidentSemanticRoot { need, work_charged } => {
                    assert!(work_charged <= budget);
                    let source = PreparedMapUpdateResidentRootSet::new(&roots, &semantic_roots)
                        .word(need.source_role())
                        .unwrap();
                    let mut child = ExecutionWord::nil();
                    owner
                        .fulfill_map_update_resident_semantic_root(
                            &domain.lease,
                            source,
                            91,
                            need.source_role(),
                            &need,
                            &mut child,
                        )
                        .unwrap();
                    let role = roots.len() + semantic_roots.len();
                    semantic_roots.push(child);
                    workspace.bind_resident_semantic_root(&need, role).unwrap();
                    admitted += 1;
                }
                Progress::RetireDuplicateResidentRoot { duplicate_role, .. } => {
                    assert_eq!(duplicate_role + 1, roots.len() + semantic_roots.len());
                    semantic_roots.pop();
                }
                Progress::ReadyMembership {
                    selected,
                    work_charged,
                } => {
                    assert_eq!(selected, Some(0));
                    assert!(work_charged <= budget);
                    ready = true;
                    break;
                }
                other => panic!("tuple lookup returned {other:?}"),
            }
        }
        assert!(ready);
        if budget == 64 {
            assert_eq!(admitted, 0);
        } else {
            assert!(admitted > 0);
        }
        if purpose == PreparedLexicalSemanticPurpose::MapMembership {
            continue;
        }
        let selected = owner
            .finish_map_update_get_map_elements_selection(
                &domain.lease,
                91,
                &mut workspace,
                PreparedMapUpdateResidentRootSet::new(&roots, &semantic_roots),
                &capability,
                PreparedLexicalSemanticOperandRef::Resident(roots[0]),
                Some(0),
                None,
            )
            .unwrap();
        let words =
            match owner.try_install_resident_get_map_elements_selection(&domain.lease, selected) {
                Ok(Ok(words)) => words,
                _ => panic!("resident selection must retain its exact value pin"),
            };
        assert_eq!(words.as_ref(), &[ExecutionWord::small(83).unwrap()]);
    }
    owner.close();
}

#[test]
fn flat_immediate_lookup_retains_mixed_key_cursor_and_value_receipt() {
    let domain = Domain::new();
    let qualification = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&EtfTerm::Nil)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let capability = qualification.lexical_semantic_capability();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let small = builder.small(1)?;
        let big = builder.bigint(NumBigInt::from(1_u8) << 100)?;
        let atom = builder.atom(Atom::known("b_var"))?;
        let selected_value = builder.small(83)?;
        let map = builder.canonical_map(
            &[(small, small), (big, small), (atom, selected_value)],
            CanonicalMapBuildBudget::new(3, 8, 100_000, MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES),
        )?;
        let output = builder.tuple(&[map, atom])?;
        builder.select_result(output)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let commit = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap();
    let roots = owner
        .with_term_ref(&domain.lease, commit.exported_root, |term| {
            [
                term.tuple_element_word(0).unwrap().unwrap(),
                term.tuple_element_word(1).unwrap().unwrap(),
            ]
        })
        .unwrap();
    for (purpose, budget) in [
        (PreparedLexicalSemanticPurpose::MapMembership, 1),
        (PreparedLexicalSemanticPurpose::GetMapElements, 1),
        (PreparedLexicalSemanticPurpose::GetMapElements, 64),
    ] {
        let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
        let mut semantic_roots = Vec::new();
        let mut selected = None;
        for _ in 0..128 {
            use PreparedMapUpdateCandidateSemanticProgress as Progress;
            let progress = owner
                .start_or_resume_map_update_semantic_pair(
                    &domain.lease,
                    92,
                    &mut workspace,
                    PreparedMapUpdateResidentRootSet::new(&roots, &semantic_roots),
                    &capability,
                    purpose,
                    PreparedLexicalSemanticOperandRef::Resident(roots[0]),
                    Some(0),
                    None,
                    PreparedLexicalSemanticOperandRef::Resident(roots[1]),
                    Some(1),
                    None,
                    budget,
                )
                .unwrap();
            match progress {
                Progress::Pending { work_charged } => assert!(work_charged <= budget),
                Progress::NeedPairCapacity { .. } => {
                    workspace.try_reserve_pending_pair_capacity().unwrap()
                }
                Progress::NeedResidentIdentityCapacity { .. } => workspace
                    .try_reserve_pending_resident_identity_capacity()
                    .unwrap(),
                Progress::NeedResidentSemanticRoot { need, work_charged } => {
                    assert!(work_charged <= budget);
                    let source = PreparedMapUpdateResidentRootSet::new(&roots, &semantic_roots)
                        .word(need.source_role())
                        .unwrap();
                    let mut child = ExecutionWord::nil();
                    owner
                        .fulfill_map_update_resident_semantic_root(
                            &domain.lease,
                            source,
                            92,
                            need.source_role(),
                            &need,
                            &mut child,
                        )
                        .unwrap();
                    let role = roots.len() + semantic_roots.len();
                    semantic_roots.push(child);
                    workspace.bind_resident_semantic_root(&need, role).unwrap();
                }
                Progress::RetireDuplicateResidentRoot { duplicate_role, .. } => {
                    assert_eq!(duplicate_role + 1, roots.len() + semantic_roots.len());
                    semantic_roots.pop();
                }
                Progress::ReadyMembership {
                    selected: candidate,
                    work_charged,
                } => {
                    assert!(work_charged <= budget);
                    selected = candidate;
                    break;
                }
                other => panic!("immediate lookup returned {other:?}"),
            }
        }
        assert_eq!(selected, Some(2));
        if purpose == PreparedLexicalSemanticPurpose::MapMembership {
            continue;
        }
        let selected = owner
            .finish_map_update_get_map_elements_selection(
                &domain.lease,
                92,
                &mut workspace,
                PreparedMapUpdateResidentRootSet::new(&roots, &semantic_roots),
                &capability,
                PreparedLexicalSemanticOperandRef::Resident(roots[0]),
                Some(0),
                None,
            )
            .unwrap();
        let words =
            match owner.try_install_resident_get_map_elements_selection(&domain.lease, selected) {
                Ok(Ok(words)) => words,
                _ => panic!("resident selection must retain its exact value pin"),
            };
        assert_eq!(words.as_ref(), &[ExecutionWord::small(83).unwrap()]);
    }
    owner.close();
}

#[test]
fn get_map_elements_selection_keeps_pins_private_and_installs_one_cohort() {
    fn select_resident(
        owner: &RegionSetOwner,
        map: ExecutionWord,
        literal: &crate::ActivatedModuleLiteralCohort,
    ) -> PreparedGetMapElementsSelectionBatch {
        let mut workspace = PreparedLexicalSemanticWorkspace::new();
        workspace.try_reserve_pair_capacity(4, 2).unwrap();
        workspace
            .begin_instruction_barrier(9, PreparedLexicalSemanticPurpose::GetMapElements)
            .unwrap();
        workspace.begin_get_map_elements_selection(1).unwrap();
        assert_eq!(workspace.begin_operand_sequence(1).unwrap(), 0);
        loop {
            let role = literal.roles().first().expect("the fixture has one key");
            let selected = literal.select_role(role).unwrap();
            let capability = literal.lexical_semantic_capability();
            let progress = selected
                .with_term_ref(|key| {
                    owner.start_or_resume_lexical_semantic_pair(
                        &mut workspace,
                        &capability,
                        PreparedLexicalSemanticPurpose::GetMapElements,
                        PreparedLexicalSemanticOperandRef::Resident(map),
                        PreparedLexicalSemanticOperandRef::Activated(&key),
                        2,
                    )
                })
                .unwrap()
                .unwrap();
            match progress {
                PreparedLexicalSemanticWorkspaceProgress::Pending { .. } => {}
                PreparedLexicalSemanticWorkspaceProgress::NeedCapacity { .. } => {
                    workspace.try_reserve_pending_pair_capacity().unwrap();
                }
                PreparedLexicalSemanticWorkspaceProgress::Ready {
                    result: PreparedLexicalSemanticResult::Membership(Some(1)),
                    ..
                } => break,
                other => panic!("GetMapElements selection returned {other:?}"),
            }
        }
        assert!(workspace.advance_operand_sequence().unwrap());
        let selected = owner
            .finish_get_map_elements_selection(
                &mut workspace,
                &literal.lexical_semantic_capability(),
                PreparedLexicalSemanticOperandRef::Resident(map),
            )
            .unwrap();
        workspace.finish_instruction_barrier();
        selected
    }

    fn routed_lookup(
        owner: &mut RegionSetOwner,
        domain: &Domain,
        map: &mut ExecutionWord,
        key: u8,
        collect_pending: bool,
        compound_key: Option<ExecutionWord>,
    ) -> Option<i64> {
        let qualification = domain
            .lease
            .activate_module_literal_image(
                &[ModuleLiteralInput::etf(&EtfTerm::Nil)],
                module_literal_activation_identity(),
                |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
            )
            .unwrap();
        let capability = qualification.lexical_semantic_capability();
        let mut roots = vec![
            *map,
            compound_key.unwrap_or_else(|| ExecutionWord::small(i64::from(key)).unwrap()),
        ];
        let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
        let mut collected = false;
        let mut found = None;
        let mut overlay_admitted = false;
        let mut duplicate_retired = false;
        for _ in 0..4096 {
            use PreparedMapUpdateCandidateSemanticProgress as Progress;
            let progress = owner
                .start_or_resume_map_update_semantic_pair(
                    &domain.lease,
                    91,
                    &mut workspace,
                    PreparedMapUpdateResidentRootSet::new(&roots, &[]),
                    &capability,
                    PreparedLexicalSemanticPurpose::GetMapElements,
                    PreparedLexicalSemanticOperandRef::Resident(roots[0]),
                    Some(0),
                    None,
                    PreparedLexicalSemanticOperandRef::Resident(roots[1]),
                    Some(1),
                    None,
                    1,
                )
                .unwrap();
            match progress {
                Progress::Pending { work_charged } => {
                    assert!(work_charged <= 1);
                    let collision = workspace.routed_lookup.as_ref().and_then(|query| {
                        let PreparedRoutedMapLookupStage::Collision { hash, candidate } =
                            query.stage
                        else {
                            return None;
                        };
                        Some((
                            hash,
                            candidate,
                            query.generation,
                            query.map_role,
                            query.key,
                            query.purpose,
                            query.candidate_role,
                        ))
                    });
                    if collect_pending
                        && !collected
                        && let Some(before) = collision
                    {
                        owner
                            .compact_stopped_roots(
                                &domain.lease,
                                RegionSetCollectionKind::Full,
                                &mut roots,
                            )
                            .unwrap();
                        owner
                            .refresh_map_update_candidate_semantics_after_collection(
                                &domain.lease,
                                91,
                                &mut workspace,
                                &roots,
                                &[],
                            )
                            .unwrap();
                        let query = workspace
                            .routed_lookup
                            .as_ref()
                            .expect("collection retains the exact lookup");
                        let PreparedRoutedMapLookupStage::Collision { hash, candidate } =
                            query.stage
                        else {
                            panic!("collection cannot restart the hash phase");
                        };
                        assert_eq!(
                            (
                                hash,
                                candidate,
                                query.generation,
                                query.map_role,
                                query.key,
                                query.purpose,
                                query.candidate_role
                            ),
                            before
                        );
                        collected = true;
                    }
                }
                Progress::NeedPairCapacity { .. } => {
                    workspace.try_reserve_pending_pair_capacity().unwrap()
                }
                Progress::NeedHashCapacity { .. } => {
                    workspace.try_reserve_pending_hash_capacity().unwrap()
                }
                Progress::NeedBindingCapacity { .. } => {
                    workspace.try_reserve_pending_binding_capacity().unwrap()
                }
                Progress::NeedResidentIdentityCapacity { .. } => workspace
                    .try_reserve_pending_resident_identity_capacity()
                    .unwrap(),
                Progress::NeedHybridScheduleCapacity { .. } => workspace
                    .try_reserve_pending_hybrid_schedule_capacity()
                    .unwrap(),
                Progress::NeedResidentSemanticRoot { need, .. } => {
                    if need.is_overlay_candidate() {
                        overlay_admitted = true;
                    }
                    let mut child = ExecutionWord::nil();
                    owner
                        .fulfill_lexical_map_update_resident_semantic_root(
                            &domain.lease,
                            &capability,
                            roots[need.source_role()],
                            91,
                            need.source_role(),
                            &need,
                            &mut child,
                        )
                        .unwrap();
                    let role = roots.len();
                    roots.push(child);
                    workspace.bind_resident_semantic_root(&need, role).unwrap();
                }
                Progress::RetireDuplicateResidentRoot { duplicate_role, .. } => {
                    assert_eq!(duplicate_role + 1, roots.len());
                    roots.pop();
                    duplicate_retired = true;
                }
                Progress::ReadyRoutedMembership {
                    found: matched,
                    work_charged,
                } => {
                    assert!(work_charged <= 1);
                    found = Some(matched);
                    break;
                }
                other => panic!("outer HAMT query must use routed completion: {other:?}"),
            }
        }
        let found = found.expect("one routed lookup remains bounded");
        if compound_key.is_some() {
            assert!(
                overlay_admitted,
                "a compound overlay key admits its exact resident root"
            );
            assert!(
                duplicate_retired,
                "the admitted key alias retires its duplicate role"
            );
        }
        if collect_pending && matches!(key, 1 | 2) {
            assert!(
                collected,
                "a present candidate survives collection while its collision route is retained"
            );
        }
        if found && collect_pending {
            let query = workspace
                .routed_lookup
                .as_ref()
                .expect("a match retains its route until selection");
            let PreparedRoutedMapLookupStage::Matched { hash, candidate } = query.stage else {
                panic!("a found key retains the matched phase");
            };
            let before = (
                hash,
                candidate,
                query.generation,
                query.map_role,
                query.key,
                query.purpose,
                query.candidate_role,
            );
            owner
                .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Full, &mut roots)
                .unwrap();
            owner
                .refresh_map_update_candidate_semantics_after_collection(
                    &domain.lease,
                    91,
                    &mut workspace,
                    &roots,
                    &[],
                )
                .unwrap();
            let query = workspace
                .routed_lookup
                .as_ref()
                .expect("collection retains the matched route");
            let PreparedRoutedMapLookupStage::Matched { hash, candidate } = query.stage else {
                panic!("matched collection cannot restart lookup");
            };
            assert_eq!(
                (
                    hash,
                    candidate,
                    query.generation,
                    query.map_role,
                    query.key,
                    query.purpose,
                    query.candidate_role
                ),
                before
            );
            assert!(
                workspace
                    .resident_publication
                    .as_ref()
                    .expect("matched selection retains publication qualification")
                    .same_publication(&owner.root_scan_identity(&domain.lease).unwrap())
            );
        }
        *map = roots[0];
        if !found {
            return None;
        }
        let selected = owner
            .finish_map_update_get_map_elements_selection(
                &domain.lease,
                91,
                &mut workspace,
                PreparedMapUpdateResidentRootSet::new(&roots, &[]),
                &capability,
                PreparedLexicalSemanticOperandRef::Resident(roots[0]),
                Some(0),
                None,
            )
            .unwrap();
        assert_eq!(selected.len(), 1);
        assert!(selected.matches_activated_qualification(&capability));
        let before = owner_projection_state(owner);
        let words = match owner
            .try_install_resident_get_map_elements_selection(&domain.lease, selected)
        {
            Ok(Ok(words)) => {
                assert_eq!(
                    key, 1,
                    "the resident override uses the nonmoving selection path"
                );
                assert_eq!(owner_projection_state(owner), before);
                words
            }
            Ok(Err(selected)) => {
                assert_eq!(
                    key, 2,
                    "the Store base value retains its imported selection"
                );
                let complete_root_count = roots.len();
                let commit = owner
                    .install_get_map_elements_selection(
                        &domain.lease,
                        complete_root_count,
                        roots.iter().copied(),
                        selected,
                        |atom| {
                            Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom))
                        },
                        RegionSetFragmentInstallVHeapBase::default(),
                    )
                    .unwrap();
                let rewritten = commit
                    .rewritten_existing_roots
                    .as_ref()
                    .expect("the complete import rewrites every admitted root");
                assert_eq!(rewritten.len(), complete_root_count);
                *map = rewritten[0];
                assert_eq!(commit.exported_roots.len(), 1);
                commit.exported_roots
            }
            Err(_) => panic!("the qualified routed selection cannot be rejected"),
        };
        let DecodedExecutionWord::Small(value) = words[0].decode().unwrap() else {
            panic!("the exact query value is a scalar");
        };
        Some(value)
    }

    let domain = Domain::new();
    let key = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&EtfTerm::SmallInteger(2))],
            crate::ModuleLiteralActivationIdentity::new(
                NonZeroU64::new(1).unwrap(),
                NonZeroU64::new(1).unwrap(),
            ),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![Some(ResidentDescriptorInput::FlatMap(
                ResidentFlatMapDescriptor::new(
                    2,
                    FlatMapPhysicalOrder::CanonicalAtBuild,
                    vec![
                        ExecutionWord::small(1).unwrap(),
                        ExecutionWord::small(10).unwrap(),
                        ExecutionWord::small(2).unwrap(),
                        ExecutionWord::small(20).unwrap(),
                    ]
                    .into_boxed_slice(),
                )
                .unwrap(),
            ))]
            .into_boxed_slice(),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 1,
        },
    )
    .unwrap();
    let map = external_word(1);
    let dropped = select_resident(&owner, map, &key);
    drop(dropped);
    assert_eq!(
        owner
            .with_owner_term_ref(map, |term| term.bounded_structural_len(0))
            .unwrap()
            .unwrap(),
        2,
        "dropping an unpublished selection retires its pin without changing the source"
    );

    let rejected = select_resident(&owner, map, &key);
    let failure = owner
        .install_get_map_elements_selection(
            &domain.lease,
            2,
            [map].into_iter(),
            rejected,
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap_err();
    assert!(matches!(
        failure.rejection,
        RegionSetPersistentMapPairRejection::Root { index: 2, .. }
    ));
    assert_eq!(
        owner
            .with_owner_term_ref(map, |term| term.bounded_structural_len(0))
            .unwrap()
            .unwrap(),
        2,
        "cardinality rejection leaves the published map intact"
    );

    let before = owner_projection_state(&owner);
    let foreign = Domain::new();
    let selected = select_resident(&owner, map, &key);
    let (selected, failure) =
        match owner.try_install_resident_get_map_elements_selection(&foreign.lease, selected) {
            Err(failure) => failure,
            _ => panic!("a foreign VM cannot publish resident selection words"),
        };
    assert!(matches!(
        failure.rejection,
        RegionSetPersistentMapPairRejection::TermDomain(_)
    ));
    assert_eq!(owner_projection_state(&owner), before);
    let words = match owner.try_install_resident_get_map_elements_selection(&domain.lease, selected)
    {
        Ok(Ok(words)) => words,
        _ => panic!("same-publication resident selection publishes without movement"),
    };
    assert_eq!(words[0].decode().unwrap(), DecodedExecutionWord::Small(20));
    assert_eq!(owner_projection_state(&owner), before);
    let stale = select_resident(&owner, map, &key);
    let selected = select_resident(&owner, map, &key);
    assert_eq!(selected.len(), 1);
    assert!(selected.matches_activated_qualification(&key.lexical_semantic_capability()));
    let commit = owner
        .install_get_map_elements_selection(
            &domain.lease,
            1,
            [map].into_iter(),
            selected,
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    assert_eq!(commit.exported_roots.len(), 1);
    assert!(
        commit
            .rewritten_existing_roots
            .as_ref()
            .is_some_and(|roots| roots.len() == 2)
    );
    assert_eq!(
        commit.exported_roots[0].decode().unwrap(),
        DecodedExecutionWord::Small(20)
    );
    assert_eq!(commit.report.exported_roots, 1);
    let after = owner_projection_state(&owner);
    assert!(matches!(
        owner.try_install_resident_get_map_elements_selection(&domain.lease, stale),
        Err((
            _,
            RegionSetPersistentMapPairFailure {
                rejection: RegionSetPersistentMapPairRejection::InvalidSource,
                ..
            }
        ))
    ));
    assert_eq!(owner_projection_state(&owner), after);
    owner.close();

    // Build the Hybrid through the same stopped point-update and removal
    // transactions as production, preserving a base hit, an override and
    // a removed base key rather than fabricating overlay route hashes.
    let store = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domain.vm.clone(),
            (1..=3)
                .map(|key| (persistent_small(key), persistent_small(key * 10)))
                .collect(),
        )
        .unwrap(),
    );
    let mut hybrid = RegionSetOwner::build(&domain.lease, hamt_only_input(&store, 1, 1)).unwrap();
    let map = external_word(1);
    let key_word = ExecutionWord::small(1).unwrap();
    let value_word = ExecutionWord::small(99).unwrap();
    let hash = store
        .map_update_hash_for_test(&persistent_small(1))
        .unwrap();
    let receipt = hybrid
        .prepare_map_update_point_receipt(
            &domain.lease,
            71,
            1,
            map,
            2,
            key_word,
            3,
            value_word,
            hash,
            PreparedMapUpdatePointRoute::Base {
                candidate: 0,
                insertion: 0,
            },
        )
        .unwrap();
    let RegionSetMapUpdatePointCommit::Changed {
        rewritten_existing_roots: roots,
        result_root_ordinal,
        ..
    } = hybrid
        .install_prepared_map_update_point(
            &domain.lease,
            71,
            Box::new([map, map, key_word, value_word]),
            receipt,
        )
        .unwrap()
    else {
        panic!("a base override must publish a Hybrid");
    };
    let map = roots[result_root_ordinal];
    assert!(
        !hybrid
            .map_update_hamt_descriptor(map)
            .unwrap()
            .origins
            .is_empty()
    );
    let removed_key = ExecutionWord::small(3).unwrap();
    let hash = store
        .map_update_hash_for_test(&persistent_small(3))
        .unwrap();
    let receipt = hybrid
        .prepare_map_remove_point_receipt(
            &domain.lease,
            72,
            1,
            map,
            2,
            removed_key,
            hash,
            PreparedMapUpdatePointRoute::BaseRemove { candidate: 0 },
        )
        .unwrap();
    let RegionSetMapUpdatePointCommit::Changed {
        rewritten_existing_roots: roots,
        result_root_ordinal,
        ..
    } = hybrid
        .install_prepared_map_update_point(
            &domain.lease,
            72,
            Box::new([map, map, removed_key]),
            receipt,
        )
        .unwrap()
    else {
        panic!("the present base key must be removed");
    };
    let mut roots = [roots[result_root_ordinal]];
    for collect in [false, true] {
        for (key, expected) in [(1, Some(99)), (2, Some(20)), (3, None), (4, None)] {
            assert_eq!(
                routed_lookup(&mut hybrid, &domain, &mut roots[0], key, collect, None),
                expected
            );
        }
    }
    hybrid.close();

    // A compound overlay candidate cannot use the immediate-key shortcut.
    // Use the ordinary point producer and query the exact same tuple root,
    // forcing admission, duplicate canonicalization and retained-route GC.
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let (tuple_key, _probe) = fragments.tuple_root(&[77]);
    let hash = store.map_update_hash_for_test(&tuple_key).unwrap();
    let mut compound = RegionSetOwner::build(&domain.lease, hamt_only_input(&store, 1, 1)).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let element = builder.small(77)?;
        let tuple = builder.tuple(&[element])?;
        builder.select_result(tuple)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([])).unwrap(),
    )
    .unwrap();
    let built = compound
        .install_prepared_term_build(
            &domain.lease,
            Box::new([external_word(1)]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap();
    let map = built.rewritten_existing_roots.as_ref().unwrap()[0];
    let tuple = built.exported_root;
    let value = ExecutionWord::small(99).unwrap();
    let receipt = compound
        .prepare_map_update_point_receipt(
            &domain.lease,
            73,
            1,
            map,
            2,
            tuple,
            3,
            value,
            hash,
            PreparedMapUpdatePointRoute::Missing { insertion: 0 },
        )
        .unwrap();
    let RegionSetMapUpdatePointCommit::Changed {
        rewritten_existing_roots: roots,
        result_root_ordinal,
        ..
    } = compound
        .install_prepared_map_update_point(
            &domain.lease,
            73,
            Box::new([map, map, tuple, value]),
            receipt,
        )
        .unwrap()
    else {
        panic!("the compound missing key publishes a resident overlay");
    };
    let mut map = roots[result_root_ordinal];
    assert_eq!(
        routed_lookup(&mut compound, &domain, &mut map, 1, true, Some(roots[2])),
        Some(99)
    );
    compound.close();
}

#[test]
fn operand_local_arithmetic_order_is_bounded_and_keeps_map_keys_exact() {
    fn activate(
        domain: &Domain,
        literal: &EtfTerm,
        generation: u64,
    ) -> crate::ActivatedModuleLiteralCohort {
        domain
            .lease
            .activate_module_literal_image(
                &[ModuleLiteralInput::etf(literal)],
                crate::ModuleLiteralActivationIdentity::new(
                    NonZeroU64::new(1).unwrap(),
                    NonZeroU64::new(generation).unwrap(),
                ),
                |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
            )
            .unwrap()
    }

    fn finish(
        owner: &RegionSetOwner,
        resident: ExecutionWord,
        cohort: &crate::ActivatedModuleLiteralCohort,
    ) -> std::cmp::Ordering {
        let mut workspace = PreparedLexicalSemanticWorkspace::new();
        workspace.try_reserve_pair_capacity(8, 4).unwrap();
        loop {
            match resume_activated_equality(
                owner,
                &mut workspace,
                resident,
                cohort,
                PreparedLexicalSemanticPurpose::ArithmeticOrder,
                1,
            )
            .unwrap()
            {
                PreparedLexicalSemanticWorkspaceProgress::Pending { work_charged } => {
                    assert_eq!(work_charged, 1);
                }
                PreparedLexicalSemanticWorkspaceProgress::NeedCapacity { work_charged, .. } => {
                    assert!(work_charged <= 1);
                    workspace.try_reserve_pending_pair_capacity().unwrap();
                }
                PreparedLexicalSemanticWorkspaceProgress::Ready {
                    result: PreparedLexicalSemanticResult::Ordering(order),
                    ..
                } => return order,
                PreparedLexicalSemanticWorkspaceProgress::Ready { result, .. } => {
                    panic!("arithmetic ordering returned {result:?}")
                }
            }
        }
    }

    let domain = Domain::new();
    let empty = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let one_float = activate(
        &domain,
        &EtfTerm::Float(erly_etf::EtfFloat::try_from(1.0).unwrap()),
        1,
    );
    let one_and_half = activate(
        &domain,
        &EtfTerm::Float(erly_etf::EtfFloat::try_from(1.5).unwrap()),
        2,
    );
    assert_eq!(
        finish(&empty, ExecutionWord::small(1).unwrap(), &one_float),
        std::cmp::Ordering::Equal
    );
    assert_eq!(
        finish(&empty, ExecutionWord::small(2).unwrap(), &one_and_half),
        std::cmp::Ordering::Greater
    );
    let two_pow_53 = activate(
        &domain,
        &EtfTerm::Float(erly_etf::EtfFloat::try_from(9_007_199_254_740_992.0).unwrap()),
        8,
    );
    assert_eq!(
        finish(
            &empty,
            ExecutionWord::small(9_007_199_254_740_993).unwrap(),
            &two_pow_53,
        ),
        std::cmp::Ordering::Greater
    );
    let negative_one_and_half = activate(
        &domain,
        &EtfTerm::Float(erly_etf::EtfFloat::try_from(-1.5).unwrap()),
        7,
    );
    assert_eq!(
        finish(
            &empty,
            ExecutionWord::small(-1).unwrap(),
            &negative_one_and_half,
        ),
        std::cmp::Ordering::Greater
    );
    assert_eq!(
        finish(
            &empty,
            ExecutionWord::small(-2).unwrap(),
            &negative_one_and_half,
        ),
        std::cmp::Ordering::Less
    );
    empty.close();

    let resident_big = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![Some(big_int(ResidentBigIntSign::Positive, &[128, 1]))]
                .into_boxed_slice(),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 1,
        },
    )
    .unwrap();
    let resident_big_word = ExecutionWord::external(ExternalKind::Boxed, 1, 0).unwrap();
    let two_pow_64 = activate(
        &domain,
        &EtfTerm::Float(erly_etf::EtfFloat::try_from(18_446_744_073_709_551_616.0).unwrap()),
        3,
    );
    assert_eq!(
        finish(&resident_big, resident_big_word, &two_pow_64),
        std::cmp::Ordering::Greater
    );
    resident_big.close();

    let resident_float = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![Some(float(18_446_744_073_709_551_616.0))]
                .into_boxed_slice(),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 1,
        },
    )
    .unwrap();
    let bigger_integer = activate(
        &domain,
        &EtfTerm::BigInt(erly_etf::BigInt {
            sign: erly_etf::Sign::Positive,
            digits: vec![128, 0, 0, 0, 0, 0, 0, 0, 1],
        }),
        4,
    );
    assert_eq!(
        finish(&resident_float, resident_big_word, &bigger_integer),
        std::cmp::Ordering::Less
    );
    resident_float.close();

    let resident_map = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![Some(ResidentDescriptorInput::FlatMap(
                ResidentFlatMapDescriptor::new(
                    1,
                    FlatMapPhysicalOrder::CanonicalAtBuild,
                    vec![
                        ExecutionWord::small(1).unwrap(),
                        ExecutionWord::small(1).unwrap(),
                    ]
                    .into_boxed_slice(),
                )
                .unwrap(),
            ))]
            .into_boxed_slice(),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 1,
        },
    )
    .unwrap();
    let resident_map_word = ExecutionWord::external(ExternalKind::Boxed, 1, 0).unwrap();
    let equal_value = activate(
        &domain,
        &EtfTerm::Map(vec![(
            EtfTerm::SmallInteger(1),
            EtfTerm::Float(erly_etf::EtfFloat::try_from(1.0).unwrap()),
        )]),
        5,
    );
    let unlike_key = activate(
        &domain,
        &EtfTerm::Map(vec![(
            EtfTerm::Float(erly_etf::EtfFloat::try_from(1.0).unwrap()),
            EtfTerm::SmallInteger(1),
        )]),
        6,
    );
    assert_eq!(
        finish(&resident_map, resident_map_word, &equal_value),
        std::cmp::Ordering::Equal
    );
    assert_eq!(
        finish(&resident_map, resident_map_word, &unlike_key),
        std::cmp::Ordering::Less
    );
    resident_map.close();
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

#[test]
fn resident_portable_hash_capacity_refusal_and_cancel_preserve_exact_source() {
    let domain = Domain::new();
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 0,
        },
    )
    .unwrap();
    let source = ExecutionWord::small(-37).unwrap();
    let mut session = owner
        .start_portable_hash_session(&domain.lease, source, RegionSetPortableHashAlgorithm::Hash2)
        .unwrap();
    let first = owner
        .advance_portable_hash_session(&domain.lease, &mut session, 1)
        .unwrap();
    assert!(matches!(
        first,
        RegionSetPortableHashProgress::NeedCapacity {
            work_charged: 0,
            need: RegionSetPortableHashCapacityNeed::Traversal { required: 1 },
        }
    ));
    let repeated = owner
        .advance_portable_hash_session(&domain.lease, &mut session, 1)
        .unwrap();
    assert!(matches!(
        repeated,
        RegionSetPortableHashProgress::NeedCapacity {
            work_charged: 0,
            need: RegionSetPortableHashCapacityNeed::Traversal { required: 1 },
        }
    ));
    assert_eq!(session.root_count(), 1);
    assert_eq!(session.into_source(), source);

    let mut session = owner
        .start_portable_hash_session(&domain.lease, source, RegionSetPortableHashAlgorithm::Hash2)
        .unwrap();
    let actual = finish_resident_portable_hash_for_test(&owner, &domain.lease, &mut session);
    let expected = expected_portable_hash(
        PortableHashAlgorithm::Hash2,
        [PortableHashEvent::Integer(-37)],
    );
    assert_eq!(actual, expected);
    assert_eq!(session.into_source(), source);
    owner.close();
}

#[test]
fn resident_portable_hash_preserves_repeated_native_record_occurrences() {
    let domain = Domain::new();
    let first = atom_registry::intern_atom(&Atom::known("portable_hash_field_first"));
    let second = atom_registry::intern_atom(&Atom::known("portable_hash_field_second"));
    let (low, low_value, high, high_value) = if first.index() < second.index() {
        (first, 20, second, 10)
    } else {
        (second, 10, first, 20)
    };
    assert!(low.index() < high.index());
    let module = atom_registry::intern_atom(&Atom::known("portable_hash_module"));
    let name = atom_registry::intern_atom(&Atom::known("portable_hash_record"));
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![Some(ResidentDescriptorInput::NativeRecord(
                ResidentNativeRecordDescriptor::new(
                    module.clone(),
                    name.clone(),
                    true,
                    vec![high.clone(), low.clone(), high.clone(), low.clone()].into_boxed_slice(),
                    vec![
                        ExecutionWord::small(high_value).unwrap(),
                        ExecutionWord::small(low_value).unwrap(),
                        ExecutionWord::small(high_value + 1).unwrap(),
                        ExecutionWord::small(low_value + 1).unwrap(),
                    ]
                    .into_boxed_slice(),
                )
                .unwrap(),
            ))]
            .into_boxed_slice(),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 1,
        },
    )
    .unwrap();
    let source = external_word(1);
    let mut cancelled = owner
        .start_portable_hash_session(&domain.lease, source, RegionSetPortableHashAlgorithm::Hash2)
        .unwrap();
    loop {
        match owner
            .advance_portable_hash_session(&domain.lease, &mut cancelled, 1)
            .unwrap()
        {
            RegionSetPortableHashProgress::Pending { .. } if cancelled.root_count() > 1 => {
                break;
            }
            RegionSetPortableHashProgress::Pending { .. } => {}
            RegionSetPortableHashProgress::NeedCapacity { need, .. } => {
                cancelled.try_reserve_capacity(need).unwrap();
            }
            other => panic!("native-record cancellation setup returned {other:?}"),
        }
    }
    assert!(cancelled.root_count() > 1);
    assert_eq!(cancelled.into_source(), source);

    let mut session = owner
        .start_portable_hash_session(&domain.lease, source, RegionSetPortableHashAlgorithm::Hash2)
        .unwrap();
    let actual = finish_resident_portable_hash_for_test(&owner, &domain.lease, &mut session);
    let expected = expected_portable_hash(
        PortableHashAlgorithm::Hash2,
        [
            PortableHashEvent::BeginNativeRecord {
                module: module.atom().as_bytes(),
                name: name.atom().as_bytes(),
                exported: true,
                field_count: 4,
            },
            PortableHashEvent::NativeRecordField {
                name: high.atom().as_bytes(),
                atom_table_index: high.index(),
            },
            PortableHashEvent::NativeRecordField {
                name: low.atom().as_bytes(),
                atom_table_index: low.index(),
            },
            PortableHashEvent::NativeRecordField {
                name: high.atom().as_bytes(),
                atom_table_index: high.index(),
            },
            PortableHashEvent::NativeRecordField {
                name: low.atom().as_bytes(),
                atom_table_index: low.index(),
            },
            PortableHashEvent::NativeRecordValue {
                atom_table_index: low.index(),
            },
            PortableHashEvent::Integer(low_value),
            PortableHashEvent::NativeRecordValue {
                atom_table_index: low.index(),
            },
            PortableHashEvent::Integer(low_value + 1),
            PortableHashEvent::NativeRecordValue {
                atom_table_index: high.index(),
            },
            PortableHashEvent::Integer(high_value),
            PortableHashEvent::NativeRecordValue {
                atom_table_index: high.index(),
            },
            PortableHashEvent::Integer(high_value + 1),
            PortableHashEvent::End,
        ],
    );
    assert_eq!(actual, expected);
    assert_eq!(session.into_source(), source);
    let mut projected = ExecutionWord::small(99).unwrap();
    assert!(
        owner
            .project_owner_native_record_value_into(source, 3, &mut projected)
            .unwrap()
    );
    assert_eq!(projected, ExecutionWord::small(low_value + 1).unwrap());
    assert!(
        !owner
            .project_owner_native_record_value_into(source, 4, &mut projected)
            .unwrap()
    );
    assert_eq!(projected, ExecutionWord::small(low_value + 1).unwrap());
    let detached = owner
        .detach_fragment_root_batch(&domain.lease, &[source])
        .unwrap();
    let mut roots = detached.fragment.into_owned_roots().unwrap().into_terms();
    let mut cursor = OwnedTermVisitCursor::new_for_portable_hash(roots.next().unwrap());
    owner.close();
    let mut hash = PortableHashStream::new(PortableHashAlgorithm::Hash2);
    hash.try_reserve_events(16).unwrap();
    loop {
        match cursor
            .resume(&mut PortableHashVisitor { hash: &mut hash }, 1)
            .unwrap()
        {
            OwnedTermVisitCursorProgress::Pending { work_charged } => {
                assert_eq!(work_charged, 1)
            }
            OwnedTermVisitCursorProgress::NeedCapacity { required, .. } => {
                cursor.reserve_work_capacity(required).unwrap()
            }
            OwnedTermVisitCursorProgress::Ready { .. } => break,
        }
    }
    assert_eq!(hash.finish().unwrap(), expected);
    drop(cursor.into_source());
}

#[test]
fn resident_portable_hash_hybrid_survives_collection_and_reuses_snapshot_state() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![Some(ResidentDescriptorInput::MapOrigin(
                ResidentMapOriginDescriptor::new([
                    ExecutionWord::small(8).unwrap(),
                    ExecutionWord::small(80).unwrap(),
                ]),
            ))]
            .into_boxed_slice(),
            hamt_descriptors: vec![hybrid_hamt_descriptor_for_origin(&domain, 1, 1)]
                .into_boxed_slice(),
            descriptor_capacity: 2,
        },
    )
    .unwrap();
    let source = external_word(2);
    let mut session = owner
        .start_portable_hash_session(&domain.lease, source, RegionSetPortableHashAlgorithm::Hash2)
        .unwrap();
    let mut collected_semantic = false;
    let mut collected_descendants = false;
    let mut capacity_needs = Vec::new();
    let actual = loop {
        match owner
            .advance_portable_hash_session(&domain.lease, &mut session, 1)
            .unwrap()
        {
            RegionSetPortableHashProgress::Pending { work_charged } => {
                assert_eq!(work_charged, 1);
                if collected_semantic
                    && !collected_descendants
                    && session.maps.first().is_some_and(|frame| frame.ready)
                    && !session.descendants.is_empty()
                {
                    collect_resident_portable_hash_for_test(
                        &mut owner,
                        &domain.lease,
                        &mut session,
                    );
                    collected_descendants = true;
                }
            }
            RegionSetPortableHashProgress::NeedCapacity { work_charged, need } => {
                assert_eq!(work_charged, 0);
                capacity_needs.push(need);
                let root_count = session.root_count();
                let repeated = owner
                    .advance_portable_hash_session(&domain.lease, &mut session, 1)
                    .unwrap();
                assert!(matches!(
                    repeated,
                    RegionSetPortableHashProgress::NeedCapacity {
                        work_charged: 0,
                        need: repeated_need,
                    } if repeated_need == need
                ));
                assert_eq!(session.root_count(), root_count);
                session.try_reserve_capacity(need).unwrap();
            }
            RegionSetPortableHashProgress::NeedResidentSemanticRoot {
                work_charged,
                frame,
                need,
                placeholder_prepared,
            } => {
                assert_eq!(work_charged, 0);
                if !placeholder_prepared {
                    continue;
                }
                if !collected_semantic {
                    collect_resident_portable_hash_for_test(
                        &mut owner,
                        &domain.lease,
                        &mut session,
                    );
                    collected_semantic = true;
                }
                owner
                    .fulfill_portable_hash_resident_semantic_root(
                        &domain.lease,
                        &mut session,
                        frame,
                        &need,
                    )
                    .unwrap();
            }
            RegionSetPortableHashProgress::Ready { hash, .. } => break hash,
        }
    };
    assert!(collected_semantic);
    assert!(collected_descendants);
    assert_eq!(session.maps.len(), 1);
    assert!(session.maps[0].ready);
    assert!(session.maps[0].workspace.is_clear());
    assert!(session.maps[0].semantic_roots.is_empty());
    for expected in [
        "Traversal",
        "ResidentRoots",
        "MapFrames",
        "MapEntries",
        "MapSemanticRoots",
        "MapSchedule",
    ] {
        assert!(
            capacity_needs.iter().any(|need| matches!(
                (expected, need),
                (
                    "Traversal",
                    RegionSetPortableHashCapacityNeed::Traversal { .. }
                ) | (
                    "ResidentRoots",
                    RegionSetPortableHashCapacityNeed::ResidentRoots { .. }
                ) | (
                    "MapFrames",
                    RegionSetPortableHashCapacityNeed::MapFrames { .. }
                ) | (
                    "MapEntries",
                    RegionSetPortableHashCapacityNeed::MapEntries { .. }
                ) | (
                    "MapSemanticRoots",
                    RegionSetPortableHashCapacityNeed::MapSemanticRoots { .. },
                ) | (
                    "MapSchedule",
                    RegionSetPortableHashCapacityNeed::MapSchedule { .. }
                )
            )),
            "Hybrid progression must expose the {expected} capacity boundary"
        );
    }
    let expected = expected_portable_hash(
        PortableHashAlgorithm::Hash2,
        [
            PortableHashEvent::BeginMap { pair_count: 2 },
            PortableHashEvent::Integer(1),
            PortableHashEvent::Integer(10),
            PortableHashEvent::Integer(8),
            PortableHashEvent::Integer(80),
            PortableHashEvent::End,
        ],
    );
    assert_eq!(actual, expected);
    owner.close();
}

#[test]
fn resident_portable_hash_visits_a_shared_nested_hybrid_for_each_occurrence() {
    let domain = Domain::new();
    let child_base = Arc::new(PersistentMapStore::new_hamt_dynamic(domain.vm.clone()));
    let child_hash = child_base
        .map_update_hash_for_test(&persistent_small(3))
        .unwrap();
    let parent_base = Arc::new(PersistentMapStore::new_hamt_dynamic(domain.vm.clone()));
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(ResidentDescriptorInput::MapOrigin(
                    ResidentMapOriginDescriptor::new([
                        ExecutionWord::small(3).unwrap(),
                        ExecutionWord::small(30).unwrap(),
                    ]),
                )),
                Some(ResidentDescriptorInput::MapOrigin(
                    ResidentMapOriginDescriptor::new([external_word(3), external_word(3)]),
                )),
            ]
            .into_boxed_slice(),
            hamt_descriptors: vec![
                hybrid_hamt_descriptor_for_store_origin_hash(child_base, 2, 1, child_hash),
                hybrid_hamt_descriptor_for_store_origin_hash(parent_base, 3, 2, 17),
            ]
            .into_boxed_slice(),
            descriptor_capacity: 4,
        },
    )
    .unwrap();
    let source = external_word(4);
    let mut session = owner
        .start_portable_hash_session(&domain.lease, source, RegionSetPortableHashAlgorithm::Hash2)
        .unwrap();
    let actual = finish_resident_portable_hash_for_test(&owner, &domain.lease, &mut session);
    assert_eq!(
        session.maps.len(),
        3,
        "the shared child is a value occurrence twice"
    );
    let expected = expected_portable_hash(
        PortableHashAlgorithm::Hash2,
        [
            PortableHashEvent::BeginMap { pair_count: 1 },
            PortableHashEvent::BeginMap { pair_count: 1 },
            PortableHashEvent::Integer(3),
            PortableHashEvent::Integer(30),
            PortableHashEvent::End,
            PortableHashEvent::BeginMap { pair_count: 1 },
            PortableHashEvent::Integer(3),
            PortableHashEvent::Integer(30),
            PortableHashEvent::End,
            PortableHashEvent::End,
        ],
    );
    assert_eq!(actual, expected);
    assert_eq!(session.into_source(), source);
    owner.close();
}

#[test]
fn resident_portable_hash_crosses_an_immutable_fragment_without_detaching_it() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let (store, backing_probe) = fragment_persistent_store(&domain, &fragments);
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            hamt_descriptors: vec![hamt_descriptor_for_store(&store, 0)].into_boxed_slice(),
            descriptor_capacity: 1,
        },
    )
    .unwrap();
    let source = external_word(1);
    let mut session = owner
        .start_portable_hash_session(&domain.lease, source, RegionSetPortableHashAlgorithm::Hash2)
        .unwrap();
    let mut saw_immutable_capacity = false;
    let actual = loop {
        match owner
            .advance_portable_hash_session(&domain.lease, &mut session, 1)
            .unwrap()
        {
            RegionSetPortableHashProgress::Pending { work_charged } => {
                assert_eq!(work_charged, 1);
            }
            RegionSetPortableHashProgress::NeedCapacity { work_charged, need } => {
                assert_eq!(work_charged, 0);
                saw_immutable_capacity |= matches!(
                    need,
                    RegionSetPortableHashCapacityNeed::ImmutableSource { .. }
                );
                session.try_reserve_capacity(need).unwrap();
            }
            RegionSetPortableHashProgress::NeedResidentSemanticRoot { .. } => {
                panic!("a detached Store must not request a resident semantic root")
            }
            RegionSetPortableHashProgress::Ready { hash, .. } => break hash,
        }
    };
    assert!(saw_immutable_capacity);
    assert_eq!(
        actual,
        expected_portable_hash(
            PortableHashAlgorithm::Hash2,
            [
                PortableHashEvent::BeginMap { pair_count: 1 },
                PortableHashEvent::BeginTuple { arity: 3 },
                PortableHashEvent::Integer(1),
                PortableHashEvent::Integer(2),
                PortableHashEvent::Integer(3),
                PortableHashEvent::End,
                PortableHashEvent::Integer(10),
                PortableHashEvent::End,
            ],
        )
    );
    assert!(backing_probe.upgrade().is_some());
    assert_eq!(session.into_source(), source);
    owner.close();
}
