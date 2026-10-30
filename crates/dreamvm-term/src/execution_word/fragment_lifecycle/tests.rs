use std::any::Any;
use std::collections::HashSet;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::{Arc, Weak};

use proptest::prelude::*;

use super::super::structural_fragment::{FragmentNumericProjection, FragmentProjectionRejection};
use super::super::term_domain::{SchedulerTermLease, TermDomainOwner};
use super::super::{
    OwnedTermBoundedVisitEvent, OwnedTermBoundedVisitor, OwnedTermVisitCursor,
    OwnedTermVisitCursorProgress,
};
use crate::external_manifest::ExternalManifestVmOwner;
use crate::{
    DecodedFragmentStorageWord, ErasedResource, FragmentBigIntSign, FragmentObjectShape,
    FragmentRootLocation, FragmentRootShape, FragmentStorageSealCandidate, ObjectKind, SegmentId,
    StructuralFragmentSegment, VmIdentityRuntimeOwner, WordCount, WordOffset, execution_word_proof,
};

use super::*;

struct FragmentTestResource {
    closed: AtomicBool,
}

impl ErasedResource for FragmentTestResource {
    fn is_closed(&self) -> bool {
        self.closed.load(AtomicOrdering::SeqCst)
    }

    fn force_close(&self) {
        self.closed.store(true, AtomicOrdering::SeqCst);
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

fn test_resource() -> ResourceRef {
    ResourceRef::from_erased(
        Arc::new(FragmentTestResource {
            closed: AtomicBool::new(false),
        }),
        "fragment::FragmentTestResource",
    )
}

struct HostileFragmentResource {
    drops: Arc<AtomicU64>,
    close_calls: Arc<AtomicU64>,
    payload_drops: Arc<AtomicU64>,
}

struct HostileFragmentResourcePanicPayload(Arc<AtomicU64>);

impl Drop for HostileFragmentResourcePanicPayload {
    fn drop(&mut self) {
        increment(&self.0, "hostile Fragment Resource panic payload drop");
        panic!("hostile Fragment Resource panic payload drop");
    }
}

impl ErasedResource for HostileFragmentResource {
    fn is_closed(&self) -> bool {
        false
    }

    fn force_close(&self) {
        increment(&self.close_calls, "hostile Fragment Resource close");
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl Drop for HostileFragmentResource {
    fn drop(&mut self) {
        increment(&self.drops, "hostile Fragment Resource drop");
        std::panic::panic_any(HostileFragmentResourcePanicPayload(Arc::clone(
            &self.payload_drops,
        )));
    }
}

fn hostile_resource(
    drops: Arc<AtomicU64>,
    close_calls: Arc<AtomicU64>,
    payload_drops: Arc<AtomicU64>,
) -> ResourceRef {
    ResourceRef::from_erased(
        Arc::new(HostileFragmentResource {
            drops,
            close_calls,
            payload_drops,
        }),
        "fragment::HostileFragmentResource",
    )
}

struct CountedFragmentResource(Arc<AtomicU64>);

impl ErasedResource for CountedFragmentResource {
    fn is_closed(&self) -> bool {
        false
    }

    fn force_close(&self) {}

    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl Drop for CountedFragmentResource {
    fn drop(&mut self) {
        increment(&self.0, "counted Fragment Resource drop");
    }
}

fn counted_resource(drops: Arc<AtomicU64>) -> ResourceRef {
    ResourceRef::from_erased(
        Arc::new(CountedFragmentResource(drops)),
        "fragment::CountedFragmentResource",
    )
}

struct FragmentMagicSaveProbe {
    saves: Arc<AtomicU64>,
}

struct HostileFragmentMagic {
    drops: Arc<AtomicU64>,
    panic_payload_drops: Arc<AtomicU64>,
}

struct HostileFragmentMagicPanicPayload(Arc<AtomicU64>);

impl Drop for HostileFragmentMagicPanicPayload {
    fn drop(&mut self) {
        increment(&self.0, "hostile Fragment Magic panic payload drop");
        panic!("hostile Fragment Magic panic payload drop");
    }
}

impl Drop for HostileFragmentMagic {
    fn drop(&mut self) {
        increment(&self.drops, "hostile Fragment Magic drop");
        std::panic::panic_any(HostileFragmentMagicPanicPayload(Arc::clone(
            &self.panic_payload_drops,
        )));
    }
}

struct CountedFragmentMagic(Arc<AtomicU64>);

impl Drop for CountedFragmentMagic {
    fn drop(&mut self) {
        increment(&self.0, "counted Fragment Magic drop");
    }
}

fn track_fragment_magic_save(
    opaque: &Arc<dyn Any + Send + Sync>,
    _reference: &Ref,
) -> Result<(), crate::MagicReferenceSaveError> {
    increment(
        &opaque
            .downcast_ref::<FragmentMagicSaveProbe>()
            .expect("Fragment Magic save probe type")
            .saves,
        "Fragment Magic save",
    );
    Ok(())
}

fn nonzero(value: u64) -> NonZeroU64 {
    NonZeroU64::new(value).expect("test value is nonzero")
}

struct TestPublicationDomain {
    _runtime_owner: VmIdentityRuntimeOwner,
    _term_owner: TermDomainOwner,
    _lease: SchedulerTermLease,
}

impl TestPublicationDomain {
    fn new(vm: VmIdentityDomain) -> Self {
        let runtime_owner = VmIdentityRuntimeOwner::new(vm);
        let (term_owner, lease) = runtime_owner.claim_term_domain_owner().unwrap();
        Self {
            _runtime_owner: runtime_owner,
            _term_owner: term_owner,
            _lease: lease,
        }
    }
}

fn structural_proof() -> (
    ValidatedFragmentStorageProof,
    StructuralFragmentSealReport,
    Weak<()>,
) {
    let proof = execution_word_proof();
    let segment_id = SegmentId::new(1).unwrap();
    let offset = WordOffset::new(0).unwrap();
    let words = vec![proof.fragment_header(ObjectKind::Tuple, 0).unwrap()];
    let starts = vec![proof.fragment_object_start(offset, FragmentObjectShape::Tuple)];
    let segment: StructuralFragmentSegment =
        proof.structural_fragment_segment(segment_id, WordCount::new(1).unwrap(), words, starts);
    let root: FragmentRootLocation =
        proof.fragment_root_location(FragmentRootShape::Boxed, segment_id, offset);
    let mut candidate: FragmentStorageSealCandidate =
        proof.fragment_storage_seal_candidate(vec![segment], vec![root]);
    let drop_probe = Arc::new(());
    let weak = Arc::downgrade(&drop_probe);
    candidate.install_drop_probe(drop_probe);
    let (proof, report) = candidate.seal().unwrap().into_parts();
    (proof, report, weak)
}

fn leased_binary_structural_proof(lease_id: u32) -> ValidatedFragmentStorageProof {
    leased_binary_window_structural_proof(lease_id, 520, 0)
}

fn resource_structural_proof(lease_id: u32) -> ValidatedFragmentStorageProof {
    let proof = execution_word_proof();
    let segment_id = SegmentId::new(1).unwrap();
    let offset = WordOffset::new(0).unwrap();
    let words = vec![
        proof.fragment_header(ObjectKind::Resource, 1).unwrap(),
        proof
            .fragment_lease_id(NonZeroU32::new(lease_id).unwrap())
            .unwrap(),
    ];
    let segment = proof.structural_fragment_segment(
        segment_id,
        WordCount::new(2).unwrap(),
        words,
        vec![proof.fragment_object_start(offset, FragmentObjectShape::Resource)],
    );
    let root = proof.fragment_root_location(FragmentRootShape::Boxed, segment_id, offset);
    proof
        .fragment_storage_seal_candidate(vec![segment], vec![root])
        .seal()
        .unwrap()
        .into_parts()
        .0
}

fn external_identity_structural_proof(
    kind: ObjectKind,
    lease_id: u32,
) -> ValidatedFragmentStorageProof {
    let proof = execution_word_proof();
    let segment_id = SegmentId::new(1).unwrap();
    let offset = WordOffset::new(0).unwrap();
    let shape = match kind {
        ObjectKind::Ref => FragmentObjectShape::Ref,
        ObjectKind::Port => FragmentObjectShape::Port,
        ObjectKind::Pid => FragmentObjectShape::Pid,
        _ => panic!("ordinary External identity kind is closed"),
    };
    let words = vec![
        proof.fragment_header(kind, 2).unwrap(),
        proof.fragment_bigint_limb(
            super::super::structural_fragment::FRAGMENT_EXTERNAL_IDENTITY_MARKER,
        ),
        proof.fragment_bigint_limb(u64::from(lease_id)),
    ];
    let segment = proof.structural_fragment_segment(
        segment_id,
        WordCount::new(3).unwrap(),
        words,
        vec![proof.fragment_object_start(offset, shape)],
    );
    let root = proof.fragment_root_location(FragmentRootShape::Boxed, segment_id, offset);
    proof
        .fragment_storage_seal_candidate(vec![segment], vec![root])
        .seal()
        .unwrap()
        .into_parts()
        .0
}

fn magic_structural_proof(lease_id: u32) -> ValidatedFragmentStorageProof {
    let proof = execution_word_proof();
    let segment_id = SegmentId::new(1).unwrap();
    let offset = WordOffset::new(0).unwrap();
    let segment = proof.structural_fragment_segment(
        segment_id,
        WordCount::new(2).unwrap(),
        vec![
            proof.fragment_header(ObjectKind::MagicRef, 1).unwrap(),
            proof
                .fragment_lease_id(NonZeroU32::new(lease_id).unwrap())
                .unwrap(),
        ],
        vec![proof.fragment_object_start(offset, FragmentObjectShape::MagicRef)],
    );
    let root = proof.fragment_root_location(FragmentRootShape::Boxed, segment_id, offset);
    proof
        .fragment_storage_seal_candidate(vec![segment], vec![root])
        .seal()
        .unwrap()
        .into_parts()
        .0
}

fn magic_pair_structural_proof(first_id: u32, second_id: u32) -> ValidatedFragmentStorageProof {
    let proof = execution_word_proof();
    let segment_id = SegmentId::new(1).unwrap();
    let words = vec![
        proof.fragment_header(ObjectKind::MagicRef, 1).unwrap(),
        proof
            .fragment_lease_id(NonZeroU32::new(first_id).unwrap())
            .unwrap(),
        proof.fragment_header(ObjectKind::MagicRef, 1).unwrap(),
        proof
            .fragment_lease_id(NonZeroU32::new(second_id).unwrap())
            .unwrap(),
    ];
    let segment = proof.structural_fragment_segment(
        segment_id,
        WordCount::new(4).unwrap(),
        words,
        vec![
            proof.fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::MagicRef),
            proof.fragment_object_start(WordOffset::new(2).unwrap(), FragmentObjectShape::MagicRef),
        ],
    );
    let roots = [0, 2].map(|offset| {
        proof.fragment_root_location(
            FragmentRootShape::Boxed,
            segment_id,
            WordOffset::new(offset).unwrap(),
        )
    });
    proof
        .fragment_storage_seal_candidate(vec![segment], roots.into())
        .seal()
        .unwrap()
        .into_parts()
        .0
}

fn mixed_binary_magic_structural_proof(
    binary_id: u32,
    magic_id: u32,
) -> ValidatedFragmentStorageProof {
    let proof = execution_word_proof();
    let segment_id = SegmentId::new(1).unwrap();
    let words = vec![
        proof.fragment_header(ObjectKind::Binary, 4).unwrap(),
        proof.fragment_bigint_limb(super::super::BINARY_WINDOW_LEASED),
        proof.fragment_bigint_limb(520),
        proof.fragment_bigint_limb(0),
        proof.fragment_bigint_limb(u64::from(binary_id)),
        proof.fragment_header(ObjectKind::MagicRef, 1).unwrap(),
        proof
            .fragment_lease_id(NonZeroU32::new(magic_id).unwrap())
            .unwrap(),
    ];
    let segment = proof.structural_fragment_segment(
        segment_id,
        WordCount::new(7).unwrap(),
        words,
        vec![
            proof.fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Binary),
            proof.fragment_object_start(WordOffset::new(5).unwrap(), FragmentObjectShape::MagicRef),
        ],
    );
    let roots = [0, 5].map(|offset| {
        proof.fragment_root_location(
            FragmentRootShape::Boxed,
            segment_id,
            WordOffset::new(offset).unwrap(),
        )
    });
    proof
        .fragment_storage_seal_candidate(vec![segment], roots.into())
        .seal()
        .unwrap()
        .into_parts()
        .0
}

fn mixed_binary_resource_magic_structural_proof(
    binary_id: u32,
    resource_id: u32,
    magic_id: u32,
) -> ValidatedFragmentStorageProof {
    let proof = execution_word_proof();
    let segment_id = SegmentId::new(1).unwrap();
    let words = vec![
        proof.fragment_header(ObjectKind::Binary, 4).unwrap(),
        proof.fragment_bigint_limb(super::super::BINARY_WINDOW_LEASED),
        proof.fragment_bigint_limb(520),
        proof.fragment_bigint_limb(0),
        proof.fragment_bigint_limb(u64::from(binary_id)),
        proof.fragment_header(ObjectKind::Resource, 1).unwrap(),
        proof
            .fragment_lease_id(NonZeroU32::new(resource_id).unwrap())
            .unwrap(),
        proof.fragment_header(ObjectKind::MagicRef, 1).unwrap(),
        proof
            .fragment_lease_id(NonZeroU32::new(magic_id).unwrap())
            .unwrap(),
    ];
    let segment = proof.structural_fragment_segment(
        segment_id,
        WordCount::new(9).unwrap(),
        words,
        vec![
            proof.fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Binary),
            proof.fragment_object_start(WordOffset::new(5).unwrap(), FragmentObjectShape::Resource),
            proof.fragment_object_start(WordOffset::new(7).unwrap(), FragmentObjectShape::MagicRef),
        ],
    );
    let roots = [
        (0, FragmentRootShape::Boxed),
        (5, FragmentRootShape::Boxed),
        (7, FragmentRootShape::Boxed),
    ]
    .map(|(offset, shape)| {
        proof.fragment_root_location(shape, segment_id, WordOffset::new(offset).unwrap())
    });
    proof
        .fragment_storage_seal_candidate(vec![segment], roots.into())
        .seal()
        .unwrap()
        .into_parts()
        .0
}

fn aliased_magic_structural_proof() -> ValidatedFragmentStorageProof {
    let proof = execution_word_proof();
    let segment_id = SegmentId::new(1).unwrap();
    let offset = WordOffset::new(0).unwrap();
    let segment = proof.structural_fragment_segment(
        segment_id,
        WordCount::new(2).unwrap(),
        vec![
            proof.fragment_header(ObjectKind::MagicRef, 1).unwrap(),
            proof
                .fragment_lease_id(NonZeroU32::new(1).unwrap())
                .unwrap(),
        ],
        vec![proof.fragment_object_start(offset, FragmentObjectShape::MagicRef)],
    );
    let root = proof.fragment_root_location(FragmentRootShape::Boxed, segment_id, offset);
    proof
        .fragment_storage_seal_candidate(vec![segment], vec![root, root])
        .seal()
        .unwrap()
        .into_parts()
        .0
}

fn resource_pair_structural_proof(first_id: u32, second_id: u32) -> ValidatedFragmentStorageProof {
    let proof = execution_word_proof();
    let segment_id = SegmentId::new(1).unwrap();
    let words = vec![
        proof.fragment_header(ObjectKind::Resource, 1).unwrap(),
        proof
            .fragment_lease_id(NonZeroU32::new(first_id).unwrap())
            .unwrap(),
        proof.fragment_header(ObjectKind::Resource, 1).unwrap(),
        proof
            .fragment_lease_id(NonZeroU32::new(second_id).unwrap())
            .unwrap(),
    ];
    let segment = proof.structural_fragment_segment(
        segment_id,
        WordCount::new(4).unwrap(),
        words,
        vec![
            proof.fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Resource),
            proof.fragment_object_start(WordOffset::new(2).unwrap(), FragmentObjectShape::Resource),
        ],
    );
    let roots = [0, 2].map(|offset| {
        proof.fragment_root_location(
            FragmentRootShape::Boxed,
            segment_id,
            WordOffset::new(offset).unwrap(),
        )
    });
    proof
        .fragment_storage_seal_candidate(vec![segment], roots.into())
        .seal()
        .unwrap()
        .into_parts()
        .0
}

fn aliased_resource_structural_proof() -> ValidatedFragmentStorageProof {
    let proof = execution_word_proof();
    let segment_id = SegmentId::new(1).unwrap();
    let offset = WordOffset::new(0).unwrap();
    let segment = proof.structural_fragment_segment(
        segment_id,
        WordCount::new(2).unwrap(),
        vec![
            proof.fragment_header(ObjectKind::Resource, 1).unwrap(),
            proof
                .fragment_lease_id(NonZeroU32::new(1).unwrap())
                .unwrap(),
        ],
        vec![proof.fragment_object_start(offset, FragmentObjectShape::Resource)],
    );
    let root = proof.fragment_root_location(FragmentRootShape::Boxed, segment_id, offset);
    proof
        .fragment_storage_seal_candidate(vec![segment], vec![root, root])
        .seal()
        .unwrap()
        .into_parts()
        .0
}

fn mixed_binary_resource_structural_proof(
    binary_id: u32,
    resource_id: u32,
) -> ValidatedFragmentStorageProof {
    let proof = execution_word_proof();
    let segment_id = SegmentId::new(1).unwrap();
    let words = vec![
        proof.fragment_header(ObjectKind::Binary, 4).unwrap(),
        proof.fragment_bigint_limb(super::super::BINARY_WINDOW_LEASED),
        proof.fragment_bigint_limb(520),
        proof.fragment_bigint_limb(0),
        proof.fragment_bigint_limb(u64::from(binary_id)),
        proof.fragment_header(ObjectKind::Resource, 1).unwrap(),
        proof
            .fragment_lease_id(NonZeroU32::new(resource_id).unwrap())
            .unwrap(),
    ];
    let segment = proof.structural_fragment_segment(
        segment_id,
        WordCount::new(7).unwrap(),
        words,
        vec![
            proof.fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Binary),
            proof.fragment_object_start(WordOffset::new(5).unwrap(), FragmentObjectShape::Resource),
        ],
    );
    let roots = [0, 5].map(|offset| {
        proof.fragment_root_location(
            FragmentRootShape::Boxed,
            segment_id,
            WordOffset::new(offset).unwrap(),
        )
    });
    proof
        .fragment_storage_seal_candidate(vec![segment], roots.into())
        .seal()
        .unwrap()
        .into_parts()
        .0
}

fn leased_binary_window_structural_proof(
    lease_id: u32,
    bit_len: u64,
    bit_start: u64,
) -> ValidatedFragmentStorageProof {
    leased_window_structural_proof(
        ObjectKind::Binary,
        FragmentObjectShape::Binary,
        lease_id,
        bit_len,
        bit_start,
    )
}

fn leased_window_structural_proof(
    kind: ObjectKind,
    shape: FragmentObjectShape,
    lease_id: u32,
    bit_len: u64,
    bit_start: u64,
) -> ValidatedFragmentStorageProof {
    let proof = execution_word_proof();
    let segment_id = SegmentId::new(1).unwrap();
    let offset = WordOffset::new(0).unwrap();
    let words = vec![
        proof.fragment_header(kind, 4).unwrap(),
        proof.fragment_bigint_limb(super::super::BINARY_WINDOW_LEASED),
        proof.fragment_bigint_limb(bit_len),
        proof.fragment_bigint_limb(bit_start),
        proof.fragment_bigint_limb(u64::from(lease_id)),
    ];
    let starts = vec![proof.fragment_object_start(offset, shape)];
    let segment =
        proof.structural_fragment_segment(segment_id, WordCount::new(5).unwrap(), words, starts);
    let root = proof.fragment_root_location(FragmentRootShape::Boxed, segment_id, offset);
    proof
        .fragment_storage_seal_candidate(vec![segment], vec![root])
        .seal()
        .unwrap()
        .into_parts()
        .0
}

fn aliased_leased_binary_structural_proof() -> ValidatedFragmentStorageProof {
    let proof = execution_word_proof();
    let segment_id = SegmentId::new(1).unwrap();
    let offset = WordOffset::new(0).unwrap();
    let words = vec![
        proof.fragment_header(ObjectKind::Binary, 4).unwrap(),
        proof.fragment_bigint_limb(super::super::BINARY_WINDOW_LEASED),
        proof.fragment_bigint_limb(520),
        proof.fragment_bigint_limb(0),
        proof.fragment_bigint_limb(1),
    ];
    let segment = proof.structural_fragment_segment(
        segment_id,
        WordCount::new(5).unwrap(),
        words,
        vec![proof.fragment_object_start(offset, FragmentObjectShape::Binary)],
    );
    let root = proof.fragment_root_location(FragmentRootShape::Boxed, segment_id, offset);
    proof
        .fragment_storage_seal_candidate(vec![segment], vec![root, root])
        .seal()
        .unwrap()
        .into_parts()
        .0
}

fn inline_binary_structural_proof() -> ValidatedFragmentStorageProof {
    let proof = execution_word_proof();
    let segment_id = SegmentId::new(1).unwrap();
    let offset = WordOffset::new(0).unwrap();
    let words = vec![
        proof.fragment_header(ObjectKind::Binary, 3).unwrap(),
        proof.fragment_bigint_limb(super::super::BINARY_WINDOW_INLINE),
        proof.fragment_bigint_limb(8),
        proof.fragment_bigint_limb(0xa5_u64 << 56),
    ];
    let segment = proof.structural_fragment_segment(
        segment_id,
        WordCount::new(4).unwrap(),
        words,
        vec![proof.fragment_object_start(offset, FragmentObjectShape::Binary)],
    );
    let root = proof.fragment_root_location(FragmentRootShape::Boxed, segment_id, offset);
    proof
        .fragment_storage_seal_candidate(vec![segment], vec![root])
        .seal()
        .unwrap()
        .into_parts()
        .0
}

fn binary_alias_window_structural_proof(
    alias_kind: ObjectKind,
    alias_bit_len: u64,
    alias_bit_start: u64,
    carrier_kind: ObjectKind,
    carrier_bit_len: u64,
    carrier_bit_start: u64,
) -> ValidatedFragmentStorageProof {
    let proof = execution_word_proof();
    let segment = SegmentId::new(1).unwrap();
    let alias_shape = match alias_kind {
        ObjectKind::Binary => FragmentObjectShape::Binary,
        ObjectKind::BitBinary => FragmentObjectShape::BitBinary,
        _ => panic!("a binary alias fixture requires a binary family"),
    };
    let carrier_shape = match carrier_kind {
        ObjectKind::Binary => FragmentObjectShape::Binary,
        ObjectKind::BitBinary => FragmentObjectShape::BitBinary,
        _ => panic!("a binary carrier fixture requires a binary family"),
    };
    let words = vec![
        proof.fragment_header(alias_kind, 4).unwrap(),
        proof.fragment_bigint_limb(super::super::BINARY_WINDOW_ALIAS),
        proof.fragment_bigint_limb(alias_bit_len),
        proof.fragment_bigint_limb(alias_bit_start),
        proof.fragment_local(
            super::super::FragmentReferenceKind::Boxed,
            segment,
            WordOffset::new(5).unwrap(),
        ),
        proof.fragment_header(carrier_kind, 4).unwrap(),
        proof.fragment_bigint_limb(super::super::BINARY_WINDOW_LEASED),
        proof.fragment_bigint_limb(carrier_bit_len),
        proof.fragment_bigint_limb(carrier_bit_start),
        proof.fragment_bigint_limb(1),
    ];
    let structural = proof.structural_fragment_segment(
        segment,
        WordCount::new(10).unwrap(),
        words,
        vec![
            proof.fragment_object_start(WordOffset::new(0).unwrap(), alias_shape),
            proof.fragment_object_start(WordOffset::new(5).unwrap(), carrier_shape),
        ],
    );
    let roots = [0, 5].map(|offset| {
        proof.fragment_root_location(
            FragmentRootShape::Boxed,
            segment,
            WordOffset::new(offset).unwrap(),
        )
    });
    proof
        .fragment_storage_seal_candidate(vec![structural], roots.into())
        .seal()
        .unwrap()
        .into_parts()
        .0
}

fn leased_binary_pair_structural_proof(
    first_id: u32,
    second_id: u32,
    split_segments: bool,
) -> ValidatedFragmentStorageProof {
    let proof = execution_word_proof();
    let object_words = |id| {
        vec![
            proof.fragment_header(ObjectKind::Binary, 4).unwrap(),
            proof.fragment_bigint_limb(super::super::BINARY_WINDOW_LEASED),
            proof.fragment_bigint_limb(520),
            proof.fragment_bigint_limb(0),
            proof.fragment_bigint_limb(u64::from(id)),
        ]
    };
    let (segments, roots) = if split_segments {
        (
            vec![
                proof.structural_fragment_segment(
                    SegmentId::new(1).unwrap(),
                    WordCount::new(5).unwrap(),
                    object_words(first_id),
                    vec![proof.fragment_object_start(
                        WordOffset::new(0).unwrap(),
                        FragmentObjectShape::Binary,
                    )],
                ),
                proof.structural_fragment_segment(
                    SegmentId::new(2).unwrap(),
                    WordCount::new(5).unwrap(),
                    object_words(second_id),
                    vec![proof.fragment_object_start(
                        WordOffset::new(0).unwrap(),
                        FragmentObjectShape::Binary,
                    )],
                ),
            ],
            vec![
                proof.fragment_root_location(
                    FragmentRootShape::Boxed,
                    SegmentId::new(1).unwrap(),
                    WordOffset::new(0).unwrap(),
                ),
                proof.fragment_root_location(
                    FragmentRootShape::Boxed,
                    SegmentId::new(2).unwrap(),
                    WordOffset::new(0).unwrap(),
                ),
            ],
        )
    } else {
        let mut words = object_words(first_id);
        words.extend(object_words(second_id));
        (
            vec![proof.structural_fragment_segment(
                SegmentId::new(1).unwrap(),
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
            )],
            vec![
                proof.fragment_root_location(
                    FragmentRootShape::Boxed,
                    SegmentId::new(1).unwrap(),
                    WordOffset::new(0).unwrap(),
                ),
                proof.fragment_root_location(
                    FragmentRootShape::Boxed,
                    SegmentId::new(1).unwrap(),
                    WordOffset::new(5).unwrap(),
                ),
            ],
        )
    };
    proof
        .fragment_storage_seal_candidate(segments, roots)
        .seal()
        .unwrap()
        .into_parts()
        .0
}

#[test]
fn joined_binary_chunks_preserve_full_words_and_unaligned_windows() {
    let first = 0x0123_4567_89ab_cdef;
    let second = 0xfedc_ba98_7654_3210;
    let proof = execution_word_proof();
    let words = [
        proof.fragment_bigint_limb(first),
        proof.fragment_bigint_limb(second),
    ];
    let inline = JoinedFragmentBinarySemanticView {
        kind: ObjectKind::Binary,
        bit_len: 128,
        storage: JoinedFragmentBinarySemanticStorage::Inline(&words),
    };
    assert_eq!(inline.chunk_bits(0), Some((first, 64)));
    assert_eq!(inline.chunk_bits(64), Some((second, 64)));
    assert_eq!(inline.chunk_bits(8), Some((0x2345_6789_abcd_effe, 64)));
    assert_eq!(inline.chunk_bits(120), Some((0x1000_0000_0000_0000, 8)));
    assert_eq!(inline.chunk_bits(128), None);

    let data = first
        .to_be_bytes()
        .into_iter()
        .chain(second.to_be_bytes())
        .collect();
    let owner = BinaryOwnerLease::try_from_prepared_bytes(data).unwrap();
    let leased = |bit_start, bit_len| JoinedFragmentBinarySemanticView {
        kind: ObjectKind::BitBinary,
        bit_len,
        storage: JoinedFragmentBinarySemanticStorage::Leased {
            bit_start,
            owner: &owner,
        },
    };
    assert_eq!(leased(0, 128).chunk_bits(0), Some((first, 64)));
    assert_eq!(
        leased(8, 120).chunk_bits(0),
        Some((0x2345_6789_abcd_effe, 64))
    );
    assert_eq!(
        leased(1, 127).chunk_bits(0),
        Some((0x0246_8acf_1357_9bdf, 64))
    );
    assert_eq!(leased(1, 127).chunk_bits(63), Some((second, 64)));
    assert_eq!(
        leased(8, 120).chunk_bits(112),
        Some((0x1000_0000_0000_0000, 8))
    );
    assert_eq!(leased(8, 120).chunk_bits(120), None);
}

#[test]
fn binary_manifest_join_is_bijective_accounted_and_closed_to_5c() {
    let vm = VmIdentityDomain::new();
    let (_manifest_owner, _manifest_domain, _fragment_owner, fragment_domain) =
        protocol(vm.clone());
    let source = fragment_domain
        .begin_binary_source(BinaryStorage::ordinary(Arc::from(vec![0x5a; 65])))
        .unwrap_or_else(|_| panic!("large ordinary owner must capture"));
    let mut builder = fragment_domain.begin_manifest().unwrap();
    let id = builder
        .acquire(
            &source,
            SegmentId::new(1).unwrap(),
            WordOffset::new(4).unwrap(),
        )
        .unwrap();
    assert_eq!(id.get().get(), 1);
    drop(source);
    let manifest = builder.seal();
    let report = manifest.retained_storage_report().unwrap();
    assert!(report.0 > 0);
    assert_eq!(report.1, 1);
    let proof = leased_binary_structural_proof(1);
    let backing_requested_bytes = proof.retained_requested_bytes().unwrap();
    let backing_requested_allocations = proof.retained_requested_allocations().unwrap();
    let building = fragment_domain.begin_local(proof, manifest).unwrap();
    assert_eq!(
        building.backing.retained_requested_bytes(),
        backing_requested_bytes.checked_add(report.0).unwrap()
    );
    assert_eq!(
        building.backing.retained_requested_allocations(),
        backing_requested_allocations.checked_add(report.1).unwrap()
    );
    let snapshot = fragment_domain.lifecycle_snapshot();
    assert_eq!(snapshot.live_manifest_requested_bytes, report.0);
    assert_eq!(snapshot.live_manifest_requested_allocations, report.1);
    assert_eq!(snapshot.live_manifest_retained_binary_bytes, 65);
    drop(building.seal().unwrap());
    let snapshot = fragment_domain.lifecycle_snapshot();
    assert_eq!(snapshot.live_manifest_requested_bytes, 0);
    assert_eq!(snapshot.live_manifest_requested_allocations, 0);
    assert_eq!(snapshot.live_manifest_retained_binary_bytes, 0);
}

#[test]
fn resource_manifest_join_is_bijective_accounted_and_closed_to_5c() {
    let vm = VmIdentityDomain::new();
    let (_manifest_owner, manifest_domain, _fragment_owner, fragment_domain) = protocol(vm.clone());
    let source = fragment_domain
        .begin_resource_source(test_resource())
        .unwrap_or_else(|_| panic!("Resource owner must capture"));
    let expected = source.owner.get().clone();
    let mut builder = fragment_domain.begin_manifest().unwrap();
    let id = builder
        .acquire_resource(
            &source,
            SegmentId::new(1).unwrap(),
            WordOffset::new(1).unwrap(),
        )
        .unwrap();
    assert_eq!(id.get().get(), 1);
    assert!(source.owner.get().ptr_eq(&expected));
    assert_eq!(expected.strong_count(), 3);
    drop(source);
    assert_eq!(expected.strong_count(), 2);
    let manifest = builder.seal();
    let report = manifest.retained_storage_report().unwrap();
    assert_eq!(
        report,
        (
            manifest
                .inner
                .retained_storage_report()
                .unwrap()
                .requested_bytes
                + u64::try_from(std::mem::size_of::<ResourceRef>()).unwrap(),
            2
        )
    );
    let building = fragment_domain
        .begin_local(resource_structural_proof(1), manifest)
        .unwrap();
    let root = building.backing.root_id(0).unwrap();
    let resolved = building.backing.resolve_root(&root).unwrap();
    let joined = building
        .backing
        .joined_resource_projection(resolved)
        .unwrap();
    assert!(joined.owner.ptr_eq(&expected));
    assert!(!joined.owner.is_closed());
    let snapshot = fragment_domain.lifecycle_snapshot();
    assert_eq!(snapshot.live_manifest_requested_bytes, report.0);
    assert_eq!(snapshot.live_manifest_requested_allocations, 2);
    assert_eq!(snapshot.live_manifest_retained_binary_bytes, 0);
    assert_eq!(manifest_domain.conservation().acquired.resource, 1);
    drop(building.seal().unwrap());
    assert_eq!(expected.strong_count(), 1);
    drop(expected);
    let snapshot = fragment_domain.lifecycle_snapshot();
    assert_eq!(snapshot.live_manifest_requested_bytes, 0);
    assert_eq!(snapshot.live_manifest_requested_allocations, 0);
    assert_eq!(manifest_domain.conservation().released.resource, 1);
}

#[test]
fn magic_manifest_join_preserves_full_shell_density_and_5c_closure() {
    let vm = VmIdentityDomain::new();
    let (_manifest_owner, manifest_domain, _fragment_owner, fragment_domain) = protocol(vm.clone());
    let identity = vm.mint_ref_words(&[7, 8, 9, 10, 11]).unwrap();
    let payload = MagicPayload::new(Arc::new(0x84_u64));
    let source = fragment_domain
        .begin_magic_source(identity.clone(), payload.clone())
        .unwrap_or_else(|_| panic!("MagicRef owner must capture"));
    let mut builder = fragment_domain.begin_manifest().unwrap();
    let id = builder
        .acquire_magic(
            &source,
            SegmentId::new(1).unwrap(),
            WordOffset::new(1).unwrap(),
        )
        .unwrap();
    assert_eq!(id.get().get(), 1);
    let manifest = builder.seal();
    assert_eq!(
        manifest.retained_storage_report(),
        Some((
            manifest
                .inner
                .retained_storage_report()
                .unwrap()
                .requested_bytes
                + u64::try_from(std::mem::size_of::<FragmentMagicOwner>()).unwrap(),
            2
        ))
    );
    assert_eq!(manifest.retained_binary_charge(), Some(0));
    let building = fragment_domain
        .begin_local(magic_structural_proof(1), manifest)
        .unwrap();
    let root = building.backing.root_id(0).unwrap();
    let resolved = building.backing.resolve_root(&root).unwrap();
    let joined = building.backing.joined_magic_projection(resolved).unwrap();
    assert_eq!(joined.identity, &identity);
    assert!(joined.payload.same_shell(&payload));
    assert_eq!(manifest_domain.conservation().acquired.magic, 1);
    drop(building.seal().unwrap());
    assert_eq!(manifest_domain.conservation().released.magic, 1);
}

#[test]
fn magic_source_and_exact_box_failures_return_the_full_shell() {
    for arm in [
        arm_magic_owner_box_reserve_fault as fn(),
        arm_magic_owner_box_capacity_fault as fn(),
    ] {
        let vm = VmIdentityDomain::new();
        let (_manifest_owner, manifest_domain, _fragment_owner, domain) = protocol(vm.clone());
        let identity = vm.mint_ref_words(&[1, 2]).unwrap();
        let payload = MagicPayload::new(Arc::new(41_u64));
        let source = domain
            .begin_magic_source(identity.clone(), payload.clone())
            .unwrap_or_else(|_| panic!("MagicRef owner must capture"));
        let mut builder = domain.begin_manifest().unwrap();
        arm();
        assert_eq!(
            builder.acquire_magic(
                &source,
                SegmentId::new(1).unwrap(),
                WordOffset::new(1).unwrap(),
            ),
            Err(FragmentManifestAcquireRejection::Storage)
        );
        assert_eq!(source.owner.get().identity, identity);
        assert!(source.owner.get().payload.same_shell(&payload));
        assert_eq!(manifest_domain.conservation().acquired.magic, 0);
        drop(builder);
        drop(source);
    }

    let local_vm = VmIdentityDomain::new();
    let foreign_vm = VmIdentityDomain::new();
    let local_publication = TestPublicationDomain::new(local_vm.clone());
    let foreign_publication = TestPublicationDomain::new(foreign_vm.clone());
    let (_manifest_owner, manifest_domain, _fragment_owner, domain) = protocol(local_vm);
    let identity = foreign_vm.mint_ref_words(&[12, 13, 14]).unwrap();
    let payload = MagicPayload::new(Arc::new(42_u64));
    let failure = domain
        .begin_magic_source(identity.clone(), payload.clone())
        .err()
        .expect("foreign Internal MagicRef must reject");
    assert_eq!(
        failure.rejection,
        FragmentMagicSourceRejection::ForeignInternal
    );
    let (returned_identity, returned_payload) = failure.into_parts();
    assert_eq!(returned_identity, identity);
    assert!(returned_payload.same_shell(&payload));
    assert_eq!(manifest_domain.conservation(), Default::default());
    drop(local_publication);
    drop(foreign_publication);
}

#[test]
fn external_identity_owner_box_faults_preserve_source_and_release_exact_incarnation() {
    use crate::{ExternalNodeLease, NodeIdentityReservation, NodeName};

    for arm in [
        arm_external_identity_owner_box_reserve_fault as fn(),
        arm_external_identity_owner_box_capacity_fault as fn(),
    ] {
        let vm = VmIdentityDomain::new();
        let (_manifest_owner, manifest_domain, _fragment_owner, domain) = protocol(vm);
        let node = NodeName::parse("fragment-owner-fault@identity.test").unwrap();
        let creation = 61;
        let lease = ExternalNodeLease::acquire(node.clone(), creation);
        let identity = Ref::external_with_lease(
            erly_symbols::Ref::new(
                erly_symbols::Atom::known(node.as_str()),
                creation,
                &[7, 11, 13],
            )
            .unwrap(),
            lease.clone(),
        );
        let source = domain
            .begin_external_ref_source(identity)
            .unwrap_or_else(|_| panic!("ordinary External Ref owner must capture"));
        let mut builder = domain.begin_manifest().unwrap();
        arm();
        assert_eq!(
            builder.acquire_external_identity(
                &source,
                SegmentId::new(1).unwrap(),
                WordOffset::new(2).unwrap(),
            ),
            Err(FragmentManifestAcquireRejection::Storage)
        );
        assert_eq!(manifest_domain.conservation().acquired.external_identity, 0);
        drop(builder);
        drop(lease);
        assert!(NodeIdentityReservation::exact(node.clone(), creation).is_err());
        drop(source);
        assert!(NodeIdentityReservation::exact(node, creation).is_ok());
    }

    let vm = VmIdentityDomain::new();
    let (_manifest_owner, manifest_domain, _fragment_owner, domain) = protocol(vm.clone());
    let local = vm.mint_ref_words(&[17, 19]).unwrap();
    let failure = domain
        .begin_external_ref_source(local.clone())
        .err()
        .expect("Internal identity must not enter the ordinary External family");
    assert_eq!(
        failure.rejection,
        FragmentExternalIdentitySourceRejection::InternalIdentity
    );
    match failure.into_owner() {
        FragmentExternalIdentityOwner::Ref(returned) => assert_eq!(returned, local),
        FragmentExternalIdentityOwner::Port(_) | FragmentExternalIdentityOwner::Pid(_) => {
            panic!("the exact rejected identity kind must return")
        }
    }

    let node = NodeName::parse("fragment-owner-accounting@identity.test").unwrap();
    let creation = 67;
    let lease = ExternalNodeLease::acquire(node.clone(), creation);
    let identity = Ref::external_with_lease(
        erly_symbols::Ref::new(
            erly_symbols::Atom::known(node.as_str()),
            creation,
            &[23, 29, 31],
        )
        .unwrap(),
        lease.clone(),
    );
    let source = domain.begin_external_ref_source(identity).unwrap();
    let mut builder = domain.begin_manifest().unwrap();
    builder
        .acquire_external_identity(
            &source,
            SegmentId::new(1).unwrap(),
            WordOffset::new(2).unwrap(),
        )
        .unwrap();
    let manifest = builder.seal();
    let base = manifest.inner.retained_storage_report().unwrap();
    assert_eq!(
        manifest.retained_storage_report(),
        Some((
            base.requested_bytes
                + u64::try_from(core::mem::size_of::<FragmentExternalIdentityOwner>()).unwrap(),
            base.requested_allocations + 1,
        ))
    );
    assert_eq!(manifest_domain.conservation().acquired.external_identity, 1);
    drop((manifest, source, lease));
    let conservation = manifest_domain.conservation();
    assert_eq!(conservation.released.external_identity, 1);
    assert_eq!(conservation.outstanding().unwrap().external_identity, 0);
    assert!(NodeIdentityReservation::exact(node, creation).is_ok());
}

#[test]
fn external_identity_manifest_join_rejects_the_wrong_owner_kind() {
    use crate::{ExternalNodeLease, NodeName};

    let vm = VmIdentityDomain::new();
    let (_manifest_owner, _manifest_domain, _fragment_owner, domain) = protocol(vm);
    let node = NodeName::parse("fragment-owner-kind@identity.test").unwrap();
    let creation = 71;
    let lease = ExternalNodeLease::acquire(node.clone(), creation);
    let port = Port::external_with_lease(
        erly_symbols::Port::new(erly_symbols::Atom::known(node.as_str()), 37, creation),
        lease,
    );
    let source = domain.begin_external_port_source(port).unwrap();
    let mut builder = domain.begin_manifest().unwrap();
    builder
        .acquire_external_identity(
            &source,
            SegmentId::new(1).unwrap(),
            WordOffset::new(2).unwrap(),
        )
        .unwrap();
    assert_eq!(
        domain
            .begin_local(
                external_identity_structural_proof(ObjectKind::Ref, 1),
                builder.seal(),
            )
            .unwrap_err(),
        FragmentBuildRejection::ManifestMetadata
    );
}

#[test]
fn magic_manifest_join_revalidates_forged_internal_vm() {
    let local_vm = VmIdentityDomain::new();
    let foreign_vm = VmIdentityDomain::new();
    let local_publication = TestPublicationDomain::new(local_vm.clone());
    let foreign_publication = TestPublicationDomain::new(foreign_vm.clone());
    let (_manifest_owner, _manifest_domain, _fragment_owner, domain) = protocol(local_vm);
    let identity = foreign_vm.mint_ref_words(&[21, 22, 23]).unwrap();
    let payload = MagicPayload::new(Arc::new(43_u64));
    let owner = match exact_magic_owner_box(ContainedFragmentMagicOwner::new(identity, payload)) {
        Ok(owner) => owner,
        Err(_) => panic!("test MagicRef owner box must allocate exactly"),
    };
    let owner_generation = ExternalOwnerGeneration::new(nonzero(1));
    let mut builder = domain.begin_manifest().unwrap();
    let id = builder
        .inner
        .acquire(
            ManifestLeaseMetadata::new(
                ExternalLeaseKind::Magic,
                owner_generation,
                ManifestSegment::new(0),
            ),
            FragmentLeaseCarrier {
                owner: ContainedFragmentLeaseOwner::magic(owner),
                owner_generation,
                segment: SegmentId::new(1).unwrap(),
                lease_word_offset: WordOffset::new(1).unwrap(),
            },
        )
        .unwrap();
    assert_eq!(id.get().get(), 1);
    assert!(matches!(
        domain.begin_local(magic_structural_proof(1), builder.seal()),
        Err(FragmentBuildRejection::ManifestMetadata)
    ));
    drop(local_publication);
    drop(foreign_publication);
}

#[test]
fn magic_source_terminal_axes_preserve_shell_and_do_not_publish_manifest_edges() {
    let vm = VmIdentityDomain::new();
    let (_manifest_owner, manifest_domain, fragment_owner, domain) = protocol(vm.clone());
    fragment_owner.close();
    let identity = vm.mint_ref_words(&[31]).unwrap();
    let payload = MagicPayload::new(Arc::new(51_u64));
    let failure = domain
        .begin_magic_source(identity.clone(), payload.clone())
        .err()
        .expect("closed Fragment domain must reject MagicRef source");
    assert_eq!(
        failure.rejection,
        FragmentMagicSourceRejection::DomainClosed
    );
    let (returned, returned_payload) = failure.into_parts();
    assert_eq!(returned, identity);
    assert!(returned_payload.same_shell(&payload));
    assert_eq!(manifest_domain.conservation(), Default::default());

    let vm = VmIdentityDomain::new();
    let runtime = VmIdentityRuntimeOwner::new(vm.clone());
    let (_manifest_owner, manifest_domain) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
    let (_fragment_owner, domain) =
        FragmentVmOwner::new(vm.clone(), manifest_domain.clone()).unwrap();
    let identity = vm.mint_ref_words(&[32, 33]).unwrap();
    let payload = MagicPayload::new(Arc::new(52_u64));
    drop(runtime);
    let failure = domain
        .begin_magic_source(identity.clone(), payload.clone())
        .err()
        .expect("terminal VM must reject MagicRef source");
    assert_eq!(failure.rejection, FragmentMagicSourceRejection::VmTerminal);
    let (returned, returned_payload) = failure.into_parts();
    assert_eq!(returned, identity);
    assert!(returned_payload.same_shell(&payload));
    assert_eq!(manifest_domain.conservation(), Default::default());

    let vm = VmIdentityDomain::new();
    let (_manifest_owner, manifest_domain, _fragment_owner, domain) = protocol(vm.clone());
    let identity = vm.mint_ref_words(&[34, 35, 36]).unwrap();
    let payload = MagicPayload::new(Arc::new(53_u64));
    vm.exhaust_fragment_generation_for_test();
    let failure = domain
        .begin_magic_source(identity.clone(), payload.clone())
        .err()
        .expect("exhausted VM cursor must reject MagicRef source");
    assert_eq!(
        failure.rejection,
        FragmentMagicSourceRejection::GenerationExhausted
    );
    let (returned, returned_payload) = failure.into_parts();
    assert_eq!(returned, identity);
    assert!(returned_payload.same_shell(&payload));
    assert_eq!(manifest_domain.conservation(), Default::default());
}

#[test]
fn closed_magic_source_rejection_does_not_burn_vm_generation() {
    let vm = VmIdentityDomain::new();
    let (_owner_a, manifest_a) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
    let (_owner_b, manifest_b) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
    let (fragment_owner_a, domain_a) = FragmentVmOwner::new(vm.clone(), manifest_a).unwrap();
    let (_fragment_owner_b, domain_b) = FragmentVmOwner::new(vm.clone(), manifest_b).unwrap();
    let before = domain_b
        .begin_magic_source(
            vm.mint_ref_words(&[71]).unwrap(),
            MagicPayload::new(Arc::new(71_u64)),
        )
        .unwrap_or_else(|_| panic!("live MagicRef source must capture"));
    fragment_owner_a.close();
    let failure = domain_a
        .begin_magic_source(
            vm.mint_ref_words(&[72]).unwrap(),
            MagicPayload::new(Arc::new(72_u64)),
        )
        .err()
        .expect("closed Fragment domain must reject MagicRef source");
    assert_eq!(
        failure.rejection,
        FragmentMagicSourceRejection::DomainClosed
    );
    let after = domain_b
        .begin_magic_source(
            vm.mint_ref_words(&[73]).unwrap(),
            MagicPayload::new(Arc::new(73_u64)),
        )
        .unwrap_or_else(|_| panic!("later MagicRef source must capture"));
    assert_eq!(
        after.owner_generation.get().get(),
        before.owner_generation.get().get() + 1
    );
}

#[test]
fn magic_manifest_entry_limit_and_bijection_failures_remain_typed() {
    let vm = VmIdentityDomain::new();
    let (_manifest_owner, manifest_domain, _fragment_owner, domain) = protocol(vm.clone());
    let source = domain
        .begin_magic_source(
            vm.mint_ref_words(&[81]).unwrap(),
            MagicPayload::new(Arc::new(81_u64)),
        )
        .unwrap_or_else(|_| panic!("MagicRef source must capture"));
    let inner = domain
        .0
        .manifest
        .begin_manifest_with_limit::<FragmentLeaseCarrier>(1)
        .unwrap();
    let mut limited = FragmentManifestBuilder {
        inner,
        domain: domain.clone(),
    };
    limited
        .acquire_magic(
            &source,
            SegmentId::new(1).unwrap(),
            WordOffset::new(1).unwrap(),
        )
        .unwrap();
    assert_eq!(
        limited.acquire_magic(
            &source,
            SegmentId::new(1).unwrap(),
            WordOffset::new(3).unwrap(),
        ),
        Err(FragmentManifestAcquireRejection::EntryLimit)
    );
    drop(limited);
    assert_eq!(manifest_domain.conservation().acquired.magic, 1);
    assert_eq!(manifest_domain.conservation().released.magic, 1);

    assert_eq!(
        domain
            .begin_local(
                magic_structural_proof(1),
                domain.empty_local_manifest().unwrap()
            )
            .unwrap_err(),
        FragmentBuildRejection::ManifestLeaseId
    );
    let mut builder = domain.begin_manifest().unwrap();
    builder
        .acquire_magic(
            &source,
            SegmentId::new(1).unwrap(),
            WordOffset::new(1).unwrap(),
        )
        .unwrap();
    assert_eq!(
        domain
            .begin_local(magic_pair_structural_proof(1, 1), builder.seal())
            .unwrap_err(),
        FragmentBuildRejection::ManifestDuplicateLease
    );
    let mut builder = domain.begin_manifest().unwrap();
    for offset in [1, 3] {
        builder
            .acquire_magic(
                &source,
                SegmentId::new(1).unwrap(),
                WordOffset::new(offset).unwrap(),
            )
            .unwrap();
    }
    assert_eq!(
        domain
            .begin_local(magic_structural_proof(1), builder.seal())
            .unwrap_err(),
        FragmentBuildRejection::ManifestUnusedLease
    );
    let mut builder = domain.begin_manifest().unwrap();
    builder
        .acquire_magic(
            &source,
            SegmentId::new(1).unwrap(),
            WordOffset::new(2).unwrap(),
        )
        .unwrap();
    assert_eq!(
        domain
            .begin_local(magic_structural_proof(1), builder.seal())
            .unwrap_err(),
        FragmentBuildRejection::ManifestLocus
    );
}

#[test]
fn magic_manifest_rejects_forged_metadata_owner_variant_and_domain() {
    for wrong_generation in [true, false] {
        let vm = VmIdentityDomain::new();
        let (_manifest_owner, _manifest_domain, _fragment_owner, domain) = protocol(vm.clone());
        let source = domain
            .begin_magic_source(
                vm.mint_ref_words(&[111]).unwrap(),
                MagicPayload::new(Arc::new(111_u64)),
            )
            .unwrap_or_else(|_| panic!("MagicRef source must capture"));
        let source_owner = source.owner.get();
        let owner = match exact_magic_owner_box(ContainedFragmentMagicOwner::new(
            source_owner.identity.clone(),
            source_owner.payload.clone(),
        )) {
            Ok(owner) => owner,
            Err(_) => panic!("test MagicRef owner box must allocate exactly"),
        };
        let carrier = FragmentLeaseCarrier {
            owner: ContainedFragmentLeaseOwner::magic(owner),
            owner_generation: source.owner_generation,
            segment: SegmentId::new(1).unwrap(),
            lease_word_offset: WordOffset::new(1).unwrap(),
        };
        let metadata = ManifestLeaseMetadata::new(
            ExternalLeaseKind::Magic,
            if wrong_generation {
                ExternalOwnerGeneration::new(
                    NonZeroU64::new(source.owner_generation.get().get() + 1).unwrap(),
                )
            } else {
                source.owner_generation
            },
            ManifestSegment::new(if wrong_generation { 0 } else { 1 }),
        );
        let mut builder = domain.begin_manifest().unwrap();
        builder.inner.acquire(metadata, carrier).unwrap();
        assert_eq!(
            domain
                .begin_local(magic_structural_proof(1), builder.seal())
                .unwrap_err(),
            FragmentBuildRejection::ManifestMetadata
        );
    }

    let vm = VmIdentityDomain::new();
    let (_manifest_owner, _manifest_domain, _fragment_owner, domain) = protocol(vm.clone());
    let magic = domain
        .begin_magic_source(
            vm.mint_ref_words(&[112]).unwrap(),
            MagicPayload::new(Arc::new(112_u64)),
        )
        .unwrap_or_else(|_| panic!("MagicRef source must capture"));
    let resource = domain
        .begin_resource_source(test_resource())
        .unwrap_or_else(|_| panic!("Resource source must capture"));
    let resource_owner =
        match exact_resource_owner_box(ContainedResourceRef::new(resource.owner.get().clone())) {
            Ok(owner) => owner,
            Err(_) => panic!("test Resource owner box must allocate exactly"),
        };
    let mut builder = domain.begin_manifest().unwrap();
    builder
        .inner
        .acquire(
            ManifestLeaseMetadata::new(
                ExternalLeaseKind::Magic,
                resource.owner_generation,
                ManifestSegment::new(0),
            ),
            FragmentLeaseCarrier {
                owner: ContainedFragmentLeaseOwner::resource(resource_owner),
                owner_generation: resource.owner_generation,
                segment: SegmentId::new(1).unwrap(),
                lease_word_offset: WordOffset::new(1).unwrap(),
            },
        )
        .unwrap();
    assert_eq!(
        domain
            .begin_local(magic_structural_proof(1), builder.seal())
            .unwrap_err(),
        FragmentBuildRejection::ManifestMetadata
    );

    let magic_owner = magic.owner.get();
    let magic_box = match exact_magic_owner_box(ContainedFragmentMagicOwner::new(
        magic_owner.identity.clone(),
        magic_owner.payload.clone(),
    )) {
        Ok(owner) => owner,
        Err(_) => panic!("test MagicRef owner box must allocate exactly"),
    };
    let mut builder = domain.begin_manifest().unwrap();
    builder
        .inner
        .acquire(
            ManifestLeaseMetadata::new(
                ExternalLeaseKind::Resource,
                magic.owner_generation,
                ManifestSegment::new(0),
            ),
            FragmentLeaseCarrier {
                owner: ContainedFragmentLeaseOwner::magic(magic_box),
                owner_generation: magic.owner_generation,
                segment: SegmentId::new(1).unwrap(),
                lease_word_offset: WordOffset::new(1).unwrap(),
            },
        )
        .unwrap();
    assert_eq!(
        domain
            .begin_local(resource_structural_proof(1), builder.seal())
            .unwrap_err(),
        FragmentBuildRejection::ManifestMetadata
    );

    let other_vm = VmIdentityDomain::new();
    let other_publication = TestPublicationDomain::new(other_vm.clone());
    let (_other_manifest_owner, _, _other_fragment_owner, other_domain) = protocol(other_vm);
    let foreign = other_domain
        .begin_magic_source(
            Ref::external(
                erly_symbols::Ref::new(
                    erly_symbols::Atom::known("peer@foreign-fragment-magic.test"),
                    1,
                    &[1, 2, 3],
                )
                .unwrap(),
            ),
            MagicPayload::new(Arc::new(113_u64)),
        )
        .unwrap_or_else(|_| panic!("foreign-domain External MagicRef source must capture"));
    let mut builder = domain.begin_manifest().unwrap();
    assert_eq!(
        builder.acquire_magic(
            &foreign,
            SegmentId::new(1).unwrap(),
            WordOffset::new(1).unwrap(),
        ),
        Err(FragmentManifestAcquireRejection::ForeignDomain)
    );
    assert!(
        magic
            .owner
            .get()
            .payload
            .same_shell(&magic.owner.get().payload)
    );
    drop(other_publication);
}

#[test]
fn hostile_magic_sources_and_manifest_entries_retire_independently() {
    let drops = Arc::new(AtomicU64::new(0));
    let panic_payload_drops = Arc::new(AtomicU64::new(0));
    let vm = VmIdentityDomain::new();
    let (_manifest_owner, _manifest_domain, fragment_owner, domain) = protocol(vm.clone());
    fragment_owner.close();
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        drop(domain.begin_magic_source(
            vm.mint_ref_words(&[121]).unwrap(),
            MagicPayload::new(Arc::new(HostileFragmentMagic {
                drops: Arc::clone(&drops),
                panic_payload_drops: Arc::clone(&panic_payload_drops),
            })),
        ));
    }));
    assert!(outcome.is_ok());
    assert_eq!(drops.load(Ordering::Relaxed), 1);
    assert_eq!(panic_payload_drops.load(Ordering::Relaxed), 0);

    let hostile_drops = Arc::new(AtomicU64::new(0));
    let hostile_panic_payload_drops = Arc::new(AtomicU64::new(0));
    let later_drops = Arc::new(AtomicU64::new(0));
    let vm = VmIdentityDomain::new();
    let (_manifest_owner, manifest_domain, _fragment_owner, domain) = protocol(vm.clone());
    let hostile = domain
        .begin_magic_source(
            vm.mint_ref_words(&[122]).unwrap(),
            MagicPayload::new(Arc::new(HostileFragmentMagic {
                drops: Arc::clone(&hostile_drops),
                panic_payload_drops: Arc::clone(&hostile_panic_payload_drops),
            })),
        )
        .unwrap_or_else(|_| panic!("hostile MagicRef source must capture"));
    let later = domain
        .begin_magic_source(
            vm.mint_ref_words(&[123]).unwrap(),
            MagicPayload::new(Arc::new(CountedFragmentMagic(Arc::clone(&later_drops)))),
        )
        .unwrap_or_else(|_| panic!("later MagicRef source must capture"));
    let mut builder = domain.begin_manifest().unwrap();
    builder
        .acquire_magic(
            &hostile,
            SegmentId::new(1).unwrap(),
            WordOffset::new(1).unwrap(),
        )
        .unwrap();
    builder
        .acquire_magic(
            &later,
            SegmentId::new(1).unwrap(),
            WordOffset::new(3).unwrap(),
        )
        .unwrap();
    drop(hostile);
    drop(later);
    let manifest = builder.seal();
    let expected_bytes = manifest
        .inner
        .retained_storage_report()
        .unwrap()
        .requested_bytes
        + u64::try_from(2 * std::mem::size_of::<FragmentMagicOwner>()).unwrap();
    let building = domain
        .begin_local(magic_pair_structural_proof(1, 2), manifest)
        .unwrap();
    assert_eq!(
        domain.lifecycle_snapshot().live_manifest_requested_bytes,
        expected_bytes
    );
    assert_eq!(
        domain
            .lifecycle_snapshot()
            .live_manifest_requested_allocations,
        3
    );
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        drop(building.seal().unwrap());
    }));
    assert!(outcome.is_ok());
    assert_eq!(hostile_drops.load(Ordering::Relaxed), 1);
    assert_eq!(hostile_panic_payload_drops.load(Ordering::Relaxed), 0);
    assert_eq!(later_drops.load(Ordering::Relaxed), 1);
    let snapshot = domain.lifecycle_snapshot();
    assert_eq!(snapshot.live_manifest_requested_bytes, 0);
    assert_eq!(snapshot.live_manifest_requested_allocations, 0);
    let conservation = manifest_domain.conservation();
    assert_eq!(conservation.acquired.magic, 2);
    assert_eq!(conservation.released.magic, 2);
    assert!(conservation.is_fully_released());
}

#[test]
fn external_magic_shell_and_mixed_manifest_keep_exact_family_accounting() {
    let vm = VmIdentityDomain::new();
    let (_manifest_owner, manifest_domain, _fragment_owner, domain) = protocol(vm.clone());
    let external_identity = Ref::external(
        erly_symbols::Ref::new(
            erly_symbols::Atom::known("peer@fragment-magic.test"),
            7,
            &[41, (1 << 16) | (1 << 17), 42, 0x43, 0],
        )
        .unwrap(),
    );
    let saves = Arc::new(AtomicU64::new(0));
    let payload = MagicPayload::with_save_hook(
        Arc::new(FragmentMagicSaveProbe {
            saves: Arc::clone(&saves),
        }),
        track_fragment_magic_save,
    );
    let magic = domain
        .begin_magic_source(external_identity.clone(), payload.clone())
        .unwrap_or_else(|_| panic!("External MagicRef source must capture"));
    let binary = domain
        .begin_binary_source(BinaryStorage::ordinary(Arc::from(vec![0x5a; 65])))
        .unwrap_or_else(|_| panic!("binary source must capture"));
    for magic_first in [false, true] {
        let mut builder = domain.begin_manifest().unwrap();
        if magic_first {
            assert_eq!(
                builder
                    .acquire_magic(
                        &magic,
                        SegmentId::new(1).unwrap(),
                        WordOffset::new(6).unwrap(),
                    )
                    .unwrap()
                    .get()
                    .get(),
                1
            );
            assert_eq!(
                builder
                    .acquire(
                        &binary,
                        SegmentId::new(1).unwrap(),
                        WordOffset::new(4).unwrap(),
                    )
                    .unwrap()
                    .get()
                    .get(),
                2
            );
        } else {
            assert_eq!(
                builder
                    .acquire(
                        &binary,
                        SegmentId::new(1).unwrap(),
                        WordOffset::new(4).unwrap(),
                    )
                    .unwrap()
                    .get()
                    .get(),
                1
            );
            assert_eq!(
                builder
                    .acquire_magic(
                        &magic,
                        SegmentId::new(1).unwrap(),
                        WordOffset::new(6).unwrap(),
                    )
                    .unwrap()
                    .get()
                    .get(),
                2
            );
        }
        let manifest = builder.seal();
        assert_eq!(
            manifest.retained_storage_report(),
            Some((
                manifest
                    .inner
                    .retained_storage_report()
                    .unwrap()
                    .requested_bytes
                    + u64::try_from(std::mem::size_of::<FragmentMagicOwner>()).unwrap(),
                2
            ))
        );
        assert_eq!(manifest.retained_binary_charge(), Some(65));
        let proof = mixed_binary_magic_structural_proof(
            if magic_first { 2 } else { 1 },
            if magic_first { 1 } else { 2 },
        );
        let building = domain.begin_local(proof, manifest).unwrap();
        let magic_root = building.backing.root_id(1).unwrap();
        let resolved = building.backing.resolve_root(&magic_root).unwrap();
        let joined = building.backing.joined_magic_projection(resolved).unwrap();
        assert_eq!(joined.identity, &external_identity);
        assert!(!joined.identity.is_internal());
        assert!(joined.payload.same_shell(&payload));
        drop(building.seal().unwrap());
    }
    let conservation = manifest_domain.conservation();
    assert_eq!(conservation.acquired.binary, 2);
    assert_eq!(conservation.acquired.magic, 2);
    assert_eq!(conservation.released.binary, 2);
    assert_eq!(conservation.released.magic, 2);
    assert_eq!(saves.load(Ordering::Relaxed), 0);
}

#[test]
fn unified_binary_resource_magic_manifest_preserves_all_three_owner_variants() {
    let vm = VmIdentityDomain::new();
    let (_manifest_owner, manifest_domain, _fragment_owner, domain) = protocol(vm.clone());
    let binary = domain
        .begin_binary_source(BinaryStorage::ordinary(Arc::from(vec![0x61; 65])))
        .unwrap_or_else(|_| panic!("binary source must capture"));
    let resource = domain
        .begin_resource_source(test_resource())
        .unwrap_or_else(|_| panic!("Resource source must capture"));
    let resource_alias = resource.owner.get().clone();
    let identity = vm.mint_ref_words(&[91, 92, 93]).unwrap();
    let payload = MagicPayload::new(Arc::new(91_u64));
    let magic = domain
        .begin_magic_source(identity.clone(), payload.clone())
        .unwrap_or_else(|_| panic!("MagicRef source must capture"));
    let mut builder = domain.begin_manifest().unwrap();
    builder
        .acquire_magic(
            &magic,
            SegmentId::new(1).unwrap(),
            WordOffset::new(8).unwrap(),
        )
        .unwrap();
    builder
        .acquire(
            &binary,
            SegmentId::new(1).unwrap(),
            WordOffset::new(4).unwrap(),
        )
        .unwrap();
    builder
        .acquire_resource(
            &resource,
            SegmentId::new(1).unwrap(),
            WordOffset::new(6).unwrap(),
        )
        .unwrap();
    let manifest = builder.seal();
    assert_eq!(
        manifest.retained_storage_report(),
        Some((
            manifest
                .inner
                .retained_storage_report()
                .unwrap()
                .requested_bytes
                + u64::try_from(
                    std::mem::size_of::<ResourceRef>() + std::mem::size_of::<FragmentMagicOwner>()
                )
                .unwrap(),
            3
        ))
    );
    assert_eq!(manifest.retained_binary_charge(), Some(65));
    let building = domain
        .begin_local(
            mixed_binary_resource_magic_structural_proof(2, 3, 1),
            manifest,
        )
        .unwrap();
    let resource_root = building.backing.root_id(1).unwrap();
    let resource_joined = building
        .backing
        .joined_resource_projection(building.backing.resolve_root(&resource_root).unwrap())
        .unwrap();
    assert!(resource_joined.owner.ptr_eq(&resource_alias));
    let magic_root = building.backing.root_id(2).unwrap();
    let magic_joined = building
        .backing
        .joined_magic_projection(building.backing.resolve_root(&magic_root).unwrap())
        .unwrap();
    assert_eq!(magic_joined.identity, &identity);
    assert!(magic_joined.payload.same_shell(&payload));
    drop(building.seal().unwrap());
    let conservation = manifest_domain.conservation();
    assert_eq!(conservation.acquired.binary, 1);
    assert_eq!(conservation.acquired.resource, 1);
    assert_eq!(conservation.acquired.magic, 1);
    assert_eq!(conservation.released, conservation.acquired);
}

#[test]
fn magic_aliases_share_one_locus_while_distinct_equal_shells_keep_two_entries() {
    let vm = VmIdentityDomain::new();
    let (_manifest_owner, manifest_domain, _fragment_owner, domain) = protocol(vm.clone());
    let identity = vm.mint_ref_words(&[101, 102, 103]).unwrap();
    let payload = MagicPayload::new(Arc::new(101_u64));
    let source = domain
        .begin_magic_source(identity.clone(), payload.clone())
        .unwrap_or_else(|_| panic!("MagicRef source must capture"));

    let mut builder = domain.begin_manifest().unwrap();
    builder
        .acquire_magic(
            &source,
            SegmentId::new(1).unwrap(),
            WordOffset::new(1).unwrap(),
        )
        .unwrap();
    let building = domain
        .begin_local(aliased_magic_structural_proof(), builder.seal())
        .unwrap();
    assert_eq!(building.backing.root_group.roots.count().get(), 2);
    assert_eq!(manifest_domain.conservation().acquired.magic, 1);
    drop(building.seal().unwrap());

    let mut builder = domain.begin_manifest().unwrap();
    for offset in [1, 3] {
        builder
            .acquire_magic(
                &source,
                SegmentId::new(1).unwrap(),
                WordOffset::new(offset).unwrap(),
            )
            .unwrap();
    }
    let manifest = builder.seal();
    assert_eq!(
        manifest.retained_storage_report(),
        Some((
            manifest
                .inner
                .retained_storage_report()
                .unwrap()
                .requested_bytes
                + u64::try_from(2 * std::mem::size_of::<FragmentMagicOwner>()).unwrap(),
            3
        ))
    );
    let building = domain
        .begin_local(magic_pair_structural_proof(1, 2), manifest)
        .unwrap();
    for index in 0..2 {
        let root = building.backing.root_id(index).unwrap();
        let joined = building
            .backing
            .joined_magic_projection(building.backing.resolve_root(&root).unwrap())
            .unwrap();
        assert_eq!(joined.identity, &identity);
        assert!(joined.payload.same_shell(&payload));
    }
    drop(building.seal().unwrap());
    assert_eq!(manifest_domain.conservation().acquired.magic, 3);
    assert_eq!(manifest_domain.conservation().released.magic, 3);
}

#[test]
fn resource_source_failure_returns_only_through_contained_escape() {
    let vm = VmIdentityDomain::new();
    let (_manifest_owner, _manifest_domain, fragment_owner, fragment_domain) = protocol(vm);
    fragment_owner.close();
    let resource = test_resource();
    let expected = resource.clone();
    let failure = match fragment_domain.begin_resource_source(resource) {
        Ok(_) => panic!("closed Fragment domain must reject Resource source"),
        Err(failure) => failure,
    };
    assert_eq!(
        failure.rejection,
        FragmentResourceSourceRejection::DomainClosed
    );
    let returned = failure.into_resource();
    assert!(returned.ptr_eq(&expected));
    assert!(!returned.is_closed());
}

#[test]
fn resource_source_terminal_and_exhausted_failures_return_exact_owner() {
    let vm = VmIdentityDomain::new();
    let runtime = VmIdentityRuntimeOwner::new(vm.clone());
    let (_manifest_owner, manifest_domain) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
    let (_fragment_owner, domain) =
        FragmentVmOwner::new(vm.clone(), manifest_domain.clone()).unwrap();
    drop(runtime);
    let resource = test_resource();
    let expected = resource.clone();
    let failure = match domain.begin_resource_source(resource) {
        Ok(_) => panic!("terminal VM must reject Resource source"),
        Err(failure) => failure,
    };
    assert_eq!(
        failure.rejection,
        FragmentResourceSourceRejection::VmTerminal
    );
    let returned = failure.into_resource();
    assert!(returned.ptr_eq(&expected));
    assert_eq!(manifest_domain.conservation(), Default::default());

    let vm = VmIdentityDomain::new();
    let (_manifest_owner, manifest_domain, _fragment_owner, domain) = protocol(vm.clone());
    vm.exhaust_fragment_generation_for_test();
    let resource = test_resource();
    let expected = resource.clone();
    let failure = match domain.begin_resource_source(resource) {
        Ok(_) => panic!("exhausted VM cursor must reject Resource source"),
        Err(failure) => failure,
    };
    assert_eq!(
        failure.rejection,
        FragmentResourceSourceRejection::GenerationExhausted
    );
    let returned = failure.into_resource();
    assert!(returned.ptr_eq(&expected));
    assert_eq!(manifest_domain.conservation(), Default::default());
}

#[test]
fn resource_owner_box_failures_preserve_source_edge_and_manifest() {
    for arm in [
        arm_resource_owner_box_reserve_fault as fn(),
        arm_resource_owner_box_capacity_fault as fn(),
    ] {
        let vm = VmIdentityDomain::new();
        let (_manifest_owner, manifest_domain, _fragment_owner, domain) = protocol(vm);
        let source = domain
            .begin_resource_source(test_resource())
            .unwrap_or_else(|_| panic!("Resource owner must capture"));
        let expected = source.owner.get().clone();
        assert_eq!(expected.strong_count(), 2);
        let mut builder = domain.begin_manifest().unwrap();
        arm();
        assert_eq!(
            builder.acquire_resource(
                &source,
                SegmentId::new(1).unwrap(),
                WordOffset::new(1).unwrap(),
            ),
            Err(FragmentManifestAcquireRejection::Storage)
        );
        assert!(source.owner.get().ptr_eq(&expected));
        assert_eq!(expected.strong_count(), 2);
        assert_eq!(manifest_domain.conservation().acquired.resource, 0);
        drop(builder);
        drop(source);
        assert_eq!(expected.strong_count(), 1);
        assert!(!expected.is_closed());
    }
}

#[test]
fn resource_manifest_entry_limit_returns_contained_carrier() {
    let vm = VmIdentityDomain::new();
    let (_manifest_owner, manifest_domain, _fragment_owner, domain) = protocol(vm);
    let source = domain
        .begin_resource_source(test_resource())
        .unwrap_or_else(|_| panic!());
    let expected = source.owner.get().clone();
    let inner = domain
        .0
        .manifest
        .begin_manifest_with_limit::<FragmentLeaseCarrier>(1)
        .unwrap();
    let mut builder = FragmentManifestBuilder {
        inner,
        domain: domain.clone(),
    };
    builder
        .acquire_resource(
            &source,
            SegmentId::new(1).unwrap(),
            WordOffset::new(1).unwrap(),
        )
        .unwrap();
    let before = expected.strong_count();
    assert_eq!(
        builder.acquire_resource(
            &source,
            SegmentId::new(1).unwrap(),
            WordOffset::new(3).unwrap(),
        ),
        Err(FragmentManifestAcquireRejection::EntryLimit)
    );
    assert_eq!(expected.strong_count(), before);
    drop(builder);
    assert_eq!(manifest_domain.conservation().acquired.resource, 1);
    assert_eq!(manifest_domain.conservation().released.resource, 1);
}

#[test]
fn resource_manifest_wrong_generation_and_segment_metadata_rejects() {
    for wrong_generation in [true, false] {
        let vm = VmIdentityDomain::new();
        let (_manifest_owner, _manifest_domain, _fragment_owner, domain) = protocol(vm);
        let source = domain
            .begin_resource_source(test_resource())
            .unwrap_or_else(|_| panic!());
        let owner = exact_resource_owner_box(ContainedResourceRef::new(source.owner.get().clone()))
            .unwrap_or_else(|_| panic!());
        let carrier = FragmentLeaseCarrier {
            owner: ContainedFragmentLeaseOwner::resource(owner),
            owner_generation: source.owner_generation,
            segment: SegmentId::new(1).unwrap(),
            lease_word_offset: WordOffset::new(1).unwrap(),
        };
        let metadata = ManifestLeaseMetadata::new(
            ExternalLeaseKind::Resource,
            if wrong_generation {
                ExternalOwnerGeneration::new(
                    NonZeroU64::new(source.owner_generation.get().get() + 1).unwrap(),
                )
            } else {
                source.owner_generation
            },
            ManifestSegment::new(if wrong_generation { 0 } else { 1 }),
        );
        let mut builder = domain.begin_manifest().unwrap();
        builder.inner.acquire(metadata, carrier).unwrap();
        assert_eq!(
            domain
                .begin_local(resource_structural_proof(1), builder.seal())
                .unwrap_err(),
            FragmentBuildRejection::ManifestMetadata
        );
    }
}

#[test]
fn closed_resource_source_rejection_does_not_burn_vm_generation() {
    let vm = VmIdentityDomain::new();
    let (_owner_a, manifest_a) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
    let (_owner_b, manifest_b) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
    let (fragment_owner_a, domain_a) = FragmentVmOwner::new(vm.clone(), manifest_a).unwrap();
    let (_fragment_owner_b, domain_b) = FragmentVmOwner::new(vm, manifest_b).unwrap();
    let before = domain_b
        .begin_resource_source(test_resource())
        .unwrap_or_else(|_| panic!());
    fragment_owner_a.close();
    let failure = match domain_a.begin_resource_source(test_resource()) {
        Ok(_) => panic!("closed Fragment domain must reject Resource source"),
        Err(failure) => failure,
    };
    assert_eq!(
        failure.rejection,
        FragmentResourceSourceRejection::DomainClosed
    );
    let after = domain_b
        .begin_resource_source(test_resource())
        .unwrap_or_else(|_| panic!());
    assert_eq!(
        after.owner_generation.get().get(),
        before.owner_generation.get().get() + 1
    );
}

#[test]
fn resource_manifest_join_rejects_missing_duplicate_unused_locus_and_foreign() {
    let vm = VmIdentityDomain::new();
    let (_manifest_owner, _manifest_domain, _fragment_owner, domain) = protocol(vm);
    assert_eq!(
        domain
            .begin_local(
                resource_structural_proof(1),
                domain.empty_local_manifest().unwrap()
            )
            .unwrap_err(),
        FragmentBuildRejection::ManifestLeaseId
    );

    let source = domain
        .begin_resource_source(test_resource())
        .unwrap_or_else(|_| panic!());
    let mut builder = domain.begin_manifest().unwrap();
    builder
        .acquire_resource(
            &source,
            SegmentId::new(1).unwrap(),
            WordOffset::new(1).unwrap(),
        )
        .unwrap();
    assert_eq!(
        domain
            .begin_local(resource_pair_structural_proof(1, 1), builder.seal())
            .unwrap_err(),
        FragmentBuildRejection::ManifestDuplicateLease
    );

    let mut builder = domain.begin_manifest().unwrap();
    for offset in [1, 3] {
        builder
            .acquire_resource(
                &source,
                SegmentId::new(1).unwrap(),
                WordOffset::new(offset).unwrap(),
            )
            .unwrap();
    }
    assert_eq!(
        domain
            .begin_local(resource_structural_proof(1), builder.seal())
            .unwrap_err(),
        FragmentBuildRejection::ManifestUnusedLease
    );

    let mut builder = domain.begin_manifest().unwrap();
    builder
        .acquire_resource(
            &source,
            SegmentId::new(1).unwrap(),
            WordOffset::new(2).unwrap(),
        )
        .unwrap();
    assert_eq!(
        domain
            .begin_local(resource_structural_proof(1), builder.seal())
            .unwrap_err(),
        FragmentBuildRejection::ManifestLocus
    );

    let other_vm = VmIdentityDomain::new();
    let (_other_manifest_owner, _, _other_fragment_owner, other_domain) = protocol(other_vm);
    let foreign = other_domain
        .begin_resource_source(test_resource())
        .unwrap_or_else(|_| panic!());
    let mut builder = domain.begin_manifest().unwrap();
    assert_eq!(
        builder.acquire_resource(
            &foreign,
            SegmentId::new(1).unwrap(),
            WordOffset::new(1).unwrap(),
        ),
        Err(FragmentManifestAcquireRejection::ForeignDomain)
    );

    let same_vm = VmIdentityDomain::new();
    let (_owner_a, manifest_a) = ExternalManifestVmOwner::new(same_vm.clone()).unwrap();
    let (_owner_b, manifest_b) = ExternalManifestVmOwner::new(same_vm.clone()).unwrap();
    let (_fragment_owner_a, domain_a) = FragmentVmOwner::new(same_vm.clone(), manifest_a).unwrap();
    let (_fragment_owner_b, domain_b) = FragmentVmOwner::new(same_vm, manifest_b).unwrap();
    let same_vm_foreign = domain_b
        .begin_resource_source(test_resource())
        .unwrap_or_else(|_| panic!());
    let before = same_vm_foreign.owner.get().strong_count();
    let mut builder = domain_a.begin_manifest().unwrap();
    assert_eq!(
        builder.acquire_resource(
            &same_vm_foreign,
            SegmentId::new(1).unwrap(),
            WordOffset::new(1).unwrap(),
        ),
        Err(FragmentManifestAcquireRejection::ForeignDomain)
    );
    assert_eq!(same_vm_foreign.owner.get().strong_count(), before);
}

#[test]
fn resource_alias_and_distinct_loci_preserve_identity_generation_and_density() {
    let vm = VmIdentityDomain::new();
    let (_manifest_owner, _manifest_domain, _fragment_owner, domain) = protocol(vm);
    let source = domain
        .begin_resource_source(test_resource())
        .unwrap_or_else(|_| panic!());
    let expected = source.owner.get().clone();

    let mut builder = domain.begin_manifest().unwrap();
    builder
        .acquire_resource(
            &source,
            SegmentId::new(1).unwrap(),
            WordOffset::new(1).unwrap(),
        )
        .unwrap();
    let manifest = builder.seal();
    assert_eq!(
        manifest.retained_storage_report(),
        Some((
            manifest
                .inner
                .retained_storage_report()
                .unwrap()
                .requested_bytes
                + u64::try_from(std::mem::size_of::<ResourceRef>()).unwrap(),
            2
        ))
    );
    domain
        .begin_local(aliased_resource_structural_proof(), manifest)
        .unwrap()
        .retire();

    let mut builder = domain.begin_manifest().unwrap();
    for offset in [1, 3] {
        builder
            .acquire_resource(
                &source,
                SegmentId::new(1).unwrap(),
                WordOffset::new(offset).unwrap(),
            )
            .unwrap();
    }
    let manifest = builder.seal();
    assert_eq!(
        manifest.retained_storage_report(),
        Some((
            manifest
                .inner
                .retained_storage_report()
                .unwrap()
                .requested_bytes
                + u64::try_from(2 * std::mem::size_of::<ResourceRef>()).unwrap(),
            3
        ))
    );
    let leases: Vec<_> = manifest.inner.leases().collect();
    assert_ne!(leases[0].id(), leases[1].id());
    assert_eq!(
        leases[0].metadata().owner_generation(),
        leases[1].metadata().owner_generation()
    );
    assert!(
        leases[0]
            .carrier()
            .owner
            .resource_owner()
            .unwrap()
            .ptr_eq(leases[1].carrier().owner.resource_owner().unwrap())
    );
    domain
        .begin_local(resource_pair_structural_proof(1, 2), manifest)
        .unwrap()
        .retire();
    assert!(source.owner.get().ptr_eq(&expected));
}

#[test]
fn closed_resource_stays_closed_through_join() {
    let vm = VmIdentityDomain::new();
    let (_manifest_owner, _manifest_domain, _fragment_owner, domain) = protocol(vm);
    let resource = test_resource();
    resource.close();
    let source = domain
        .begin_resource_source(resource.clone())
        .unwrap_or_else(|_| panic!());
    let mut builder = domain.begin_manifest().unwrap();
    builder
        .acquire_resource(
            &source,
            SegmentId::new(1).unwrap(),
            WordOffset::new(1).unwrap(),
        )
        .unwrap();
    let building = domain
        .begin_local(resource_structural_proof(1), builder.seal())
        .unwrap();
    let root = building.backing.root_id(0).unwrap();
    let joined = building
        .backing
        .joined_resource_projection(building.backing.resolve_root(&root).unwrap())
        .unwrap();
    assert!(joined.owner.ptr_eq(&resource));
    assert!(joined.owner.is_closed());
    building.retire();
}

#[test]
fn mixed_binary_resource_manifest_is_one_bijection_in_both_entry_orders() {
    for resource_first in [false, true] {
        let vm = VmIdentityDomain::new();
        let (_manifest_owner, _manifest_domain, _fragment_owner, domain) = protocol(vm);
        let binary = domain
            .begin_binary_source(BinaryStorage::ordinary(Arc::from(vec![0x5a; 65])))
            .unwrap_or_else(|_| panic!());
        let resource = domain
            .begin_resource_source(test_resource())
            .unwrap_or_else(|_| panic!());
        let mut builder = domain.begin_manifest().unwrap();
        let (binary_id, resource_id) = if resource_first {
            let resource_id = builder
                .acquire_resource(
                    &resource,
                    SegmentId::new(1).unwrap(),
                    WordOffset::new(6).unwrap(),
                )
                .unwrap();
            let binary_id = builder
                .acquire(
                    &binary,
                    SegmentId::new(1).unwrap(),
                    WordOffset::new(4).unwrap(),
                )
                .unwrap();
            (binary_id, resource_id)
        } else {
            let binary_id = builder
                .acquire(
                    &binary,
                    SegmentId::new(1).unwrap(),
                    WordOffset::new(4).unwrap(),
                )
                .unwrap();
            let resource_id = builder
                .acquire_resource(
                    &resource,
                    SegmentId::new(1).unwrap(),
                    WordOffset::new(6).unwrap(),
                )
                .unwrap();
            (binary_id, resource_id)
        };
        let manifest = builder.seal();
        assert_eq!(
            manifest.retained_storage_report(),
            Some((
                manifest
                    .inner
                    .retained_storage_report()
                    .unwrap()
                    .requested_bytes
                    + u64::try_from(std::mem::size_of::<ResourceRef>()).unwrap(),
                2
            ))
        );
        assert_eq!(manifest.retained_binary_charge(), Some(65));
        domain
            .begin_local(
                mixed_binary_resource_structural_proof(
                    binary_id.get().get(),
                    resource_id.get().get(),
                ),
                manifest,
            )
            .unwrap()
            .retire();
    }
}

#[test]
fn resource_shell_rejects_binary_carrier_and_binary_shell_rejects_resource_carrier() {
    let vm = VmIdentityDomain::new();
    let (_manifest_owner, _manifest_domain, _fragment_owner, domain) = protocol(vm);
    let binary = domain
        .begin_binary_source(BinaryStorage::ordinary(Arc::from(vec![0; 65])))
        .unwrap_or_else(|_| panic!());
    let resource = domain
        .begin_resource_source(test_resource())
        .unwrap_or_else(|_| panic!());

    let mut builder = domain.begin_manifest().unwrap();
    builder
        .acquire(
            &binary,
            SegmentId::new(1).unwrap(),
            WordOffset::new(1).unwrap(),
        )
        .unwrap();
    assert_eq!(
        domain
            .begin_local(resource_structural_proof(1), builder.seal())
            .unwrap_err(),
        FragmentBuildRejection::ManifestMetadata
    );

    let mut builder = domain.begin_manifest().unwrap();
    builder
        .acquire_resource(
            &resource,
            SegmentId::new(1).unwrap(),
            WordOffset::new(4).unwrap(),
        )
        .unwrap();
    assert_eq!(
        domain
            .begin_local(leased_binary_structural_proof(1), builder.seal())
            .unwrap_err(),
        FragmentBuildRejection::ManifestMetadata
    );
}

#[test]
fn hostile_resource_carriers_retire_all_entries_and_final_shared_owner() {
    let vm = VmIdentityDomain::new();
    let (_manifest_owner, manifest_domain, _fragment_owner, domain) = protocol(vm);
    let drops = Arc::new(AtomicU64::new(0));
    let closes = Arc::new(AtomicU64::new(0));
    let payload_drops = Arc::new(AtomicU64::new(0));
    let later_drops = Arc::new(AtomicU64::new(0));
    let first = domain
        .begin_resource_source(hostile_resource(
            Arc::clone(&drops),
            Arc::clone(&closes),
            Arc::clone(&payload_drops),
        ))
        .unwrap_or_else(|_| panic!());
    let second = domain
        .begin_resource_source(counted_resource(Arc::clone(&later_drops)))
        .unwrap_or_else(|_| panic!());
    let mut builder = domain.begin_manifest().unwrap();
    builder
        .acquire_resource(
            &first,
            SegmentId::new(1).unwrap(),
            WordOffset::new(1).unwrap(),
        )
        .unwrap();
    builder
        .acquire_resource(
            &second,
            SegmentId::new(1).unwrap(),
            WordOffset::new(3).unwrap(),
        )
        .unwrap();
    drop(first);
    drop(second);
    let shared = domain
        .begin_local(resource_pair_structural_proof(1, 2), builder.seal())
        .unwrap()
        .seal()
        .unwrap()
        .into_shared()
        .unwrap();
    assert_eq!(drops.load(Ordering::Relaxed), 0);
    let result = catch_unwind(AssertUnwindSafe(|| drop(shared)));
    assert!(result.is_ok());
    assert_eq!(drops.load(Ordering::Relaxed), 1);
    assert_eq!(closes.load(Ordering::Relaxed), 0);
    assert_eq!(payload_drops.load(Ordering::Relaxed), 0);
    assert_eq!(later_drops.load(Ordering::Relaxed), 1);
    assert_eq!(manifest_domain.conservation().released.resource, 2);
    let snapshot = domain.lifecycle_snapshot();
    assert_eq!(snapshot.live_registrations, 0);
    assert_eq!(snapshot.live_manifest_requested_bytes, 0);
    assert_eq!(snapshot.live_manifest_requested_allocations, 0);
    assert_eq!(snapshot.retirements, 1);
}

#[test]
fn ignored_hostile_resource_source_failure_is_contained() {
    let vm = VmIdentityDomain::new();
    let (_manifest_owner, _manifest_domain, fragment_owner, domain) = protocol(vm);
    fragment_owner.close();
    let drops = Arc::new(AtomicU64::new(0));
    let closes = Arc::new(AtomicU64::new(0));
    let payload_drops = Arc::new(AtomicU64::new(0));
    let result = catch_unwind(AssertUnwindSafe(|| {
        drop(domain.begin_resource_source(hostile_resource(
            Arc::clone(&drops),
            Arc::clone(&closes),
            Arc::clone(&payload_drops),
        )));
    }));
    assert!(result.is_ok());
    assert_eq!(drops.load(Ordering::Relaxed), 1);
    assert_eq!(closes.load(Ordering::Relaxed), 0);
    assert_eq!(payload_drops.load(Ordering::Relaxed), 0);
}

#[test]
fn binary_manifest_join_rejects_missing_duplicate_unused_and_foreign_entries() {
    let vm = VmIdentityDomain::new();
    let (_manifest_owner, _manifest_domain, _fragment_owner, domain) = protocol(vm);

    let manifest = domain.empty_local_manifest().unwrap();
    assert_eq!(
        domain
            .begin_local(leased_binary_structural_proof(1), manifest)
            .unwrap_err(),
        FragmentBuildRejection::ManifestLeaseId
    );

    let source = domain
        .begin_binary_source(BinaryStorage::ordinary(Arc::from(vec![0; 65])))
        .unwrap_or_else(|_| panic!("large ordinary owner must capture"));
    let mut builder = domain.begin_manifest().unwrap();
    builder
        .acquire(
            &source,
            SegmentId::new(1).unwrap(),
            WordOffset::new(4).unwrap(),
        )
        .unwrap();
    builder
        .acquire(
            &source,
            SegmentId::new(1).unwrap(),
            WordOffset::new(9).unwrap(),
        )
        .unwrap();
    drop(source);
    assert_eq!(
        domain
            .begin_local(leased_binary_structural_proof(1), builder.seal())
            .unwrap_err(),
        FragmentBuildRejection::ManifestUnusedLease
    );

    let source = domain
        .begin_binary_source(BinaryStorage::ordinary(Arc::from(vec![0; 65])))
        .unwrap_or_else(|_| panic!("large ordinary owner must capture"));
    let mut builder = domain.begin_manifest().unwrap();
    builder
        .acquire(
            &source,
            SegmentId::new(1).unwrap(),
            WordOffset::new(4).unwrap(),
        )
        .unwrap();
    drop(source);
    assert_eq!(
        domain
            .begin_local(
                leased_binary_pair_structural_proof(1, 1, false),
                builder.seal()
            )
            .unwrap_err(),
        FragmentBuildRejection::ManifestDuplicateLease
    );

    let source = domain
        .begin_binary_source(BinaryStorage::ordinary(Arc::from(vec![0; 65])))
        .unwrap_or_else(|_| panic!("large ordinary owner must capture"));
    let mut builder = domain.begin_manifest().unwrap();
    builder
        .acquire(
            &source,
            SegmentId::new(1).unwrap(),
            WordOffset::new(9).unwrap(),
        )
        .unwrap();
    builder
        .acquire(
            &source,
            SegmentId::new(1).unwrap(),
            WordOffset::new(4).unwrap(),
        )
        .unwrap();
    drop(source);
    assert_eq!(
        domain
            .begin_local(
                leased_binary_pair_structural_proof(1, 2, false),
                builder.seal()
            )
            .unwrap_err(),
        FragmentBuildRejection::ManifestLocus
    );

    let other_vm = VmIdentityDomain::new();
    let (_other_manifest_owner, _, _other_fragment_owner, other_domain) = protocol(other_vm);
    let foreign = other_domain
        .begin_binary_source(BinaryStorage::ordinary(Arc::from(vec![0; 65])))
        .unwrap_or_else(|_| panic!("large ordinary owner must capture"));
    let mut builder = domain.begin_manifest().unwrap();
    assert_eq!(
        builder
            .acquire(
                &foreign,
                SegmentId::new(1).unwrap(),
                WordOffset::new(4).unwrap()
            )
            .unwrap_err(),
        FragmentManifestAcquireRejection::ForeignDomain
    );

    let same_vm = VmIdentityDomain::new();
    let (_owner_a, manifest_a) = ExternalManifestVmOwner::new(same_vm.clone()).unwrap();
    let (_owner_b, manifest_b) = ExternalManifestVmOwner::new(same_vm.clone()).unwrap();
    let (_fragment_owner_a, domain_a) = FragmentVmOwner::new(same_vm.clone(), manifest_a).unwrap();
    let (_fragment_owner_b, domain_b) = FragmentVmOwner::new(same_vm, manifest_b).unwrap();
    let same_vm_foreign = domain_b
        .begin_binary_source(BinaryStorage::ordinary(Arc::from(vec![0; 65])))
        .unwrap_or_else(|_| panic!("large ordinary owner must capture"));
    let mut builder = domain_a.begin_manifest().unwrap();
    assert_eq!(
        builder
            .acquire(
                &same_vm_foreign,
                SegmentId::new(1).unwrap(),
                WordOffset::new(4).unwrap()
            )
            .unwrap_err(),
        FragmentManifestAcquireRejection::ForeignDomain
    );
}

#[test]
fn binary_source_generation_groups_are_exact_and_invalid_owner_is_returned() {
    let vm = VmIdentityDomain::new();
    let (_manifest_owner, _manifest_domain, _fragment_owner, domain) = protocol(vm);
    let source = domain
        .begin_binary_source(BinaryStorage::ordinary(Arc::from(vec![0; 65])))
        .unwrap_or_else(|_| panic!("large ordinary owner must capture"));
    let other = domain
        .begin_binary_source(BinaryStorage::ordinary(Arc::from(vec![1; 65])))
        .unwrap_or_else(|_| panic!("large ordinary owner must capture"));
    let mut builder = domain.begin_manifest().unwrap();
    builder
        .acquire(
            &source,
            SegmentId::new(1).unwrap(),
            WordOffset::new(4).unwrap(),
        )
        .unwrap();
    builder
        .acquire(
            &source,
            SegmentId::new(2).unwrap(),
            WordOffset::new(4).unwrap(),
        )
        .unwrap();
    builder
        .acquire(
            &other,
            SegmentId::new(3).unwrap(),
            WordOffset::new(4).unwrap(),
        )
        .unwrap();
    let manifest = builder.seal();
    let generations: Vec<_> = manifest
        .inner
        .leases()
        .map(|lease| lease.metadata().owner_generation())
        .collect();
    assert_eq!(generations[0], generations[1]);
    assert_ne!(generations[0], generations[2]);

    let root = Arc::<[u8]>::from(vec![2; 64]);
    let root_id = Arc::as_ptr(&root) as *const () as usize;
    let failure = domain
        .begin_binary_source(BinaryStorage::ordinary(root))
        .err()
        .expect("small ordinary owner must reject");
    assert_eq!(
        failure.rejection,
        FragmentBinarySourceRejection::Owner(BinaryOwnerLeaseRejection::UnforcedInlineSizedOwner)
    );
    assert_eq!(failure.storage.refc_info().id, root_id);

    let after_invalid = domain
        .begin_binary_source(BinaryStorage::ordinary(Arc::from(vec![4; 65])))
        .unwrap_or_else(|_| panic!("large ordinary owner must capture"));
    assert_eq!(
        after_invalid.owner_generation.get().get(),
        other.owner_generation.get().get() + 1,
        "invalid owner preflight does not consume the VM generation cursor"
    );
}

#[test]
fn binary_source_domain_terminal_and_exhausted_failures_return_exact_storage() {
    fn assert_returned(
        failure: FragmentBinarySourceFailure,
        expected: FragmentBinarySourceRejection,
        expected_id: usize,
    ) {
        assert_eq!(failure.rejection, expected);
        assert_eq!(failure.storage.refc_info().id, expected_id);
        assert_eq!(failure.storage.as_slice(), &[0x6d; 65]);
    }

    let vm = VmIdentityDomain::new();
    let (manifest_owner, manifest_domain) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
    let (fragment_owner, domain) = FragmentVmOwner::new(vm, manifest_domain.clone()).unwrap();
    fragment_owner.close();
    let root = Arc::<[u8]>::from(vec![0x6d; 65]);
    let id = Arc::as_ptr(&root) as *const () as usize;
    assert_returned(
        domain
            .begin_binary_source(BinaryStorage::ordinary(root))
            .err()
            .unwrap(),
        FragmentBinarySourceRejection::DomainClosed,
        id,
    );
    assert_eq!(domain.lifecycle_snapshot(), Default::default());
    assert_eq!(manifest_domain.conservation(), Default::default());
    drop(manifest_owner);

    let vm = VmIdentityDomain::new();
    let runtime = VmIdentityRuntimeOwner::new(vm.clone());
    let (manifest_owner, manifest_domain) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
    let (_fragment_owner, domain) =
        FragmentVmOwner::new(vm.clone(), manifest_domain.clone()).unwrap();
    drop(runtime);
    let root = Arc::<[u8]>::from(vec![0x6d; 65]);
    let id = Arc::as_ptr(&root) as *const () as usize;
    assert_returned(
        domain
            .begin_binary_source(BinaryStorage::ordinary(root))
            .err()
            .unwrap(),
        FragmentBinarySourceRejection::VmTerminal,
        id,
    );
    assert_eq!(domain.lifecycle_snapshot(), Default::default());
    assert_eq!(manifest_domain.conservation(), Default::default());
    drop(manifest_owner);

    let vm = VmIdentityDomain::new();
    let (manifest_owner, manifest_domain, _fragment_owner, domain) = protocol(vm.clone());
    vm.exhaust_fragment_generation_for_test();
    let root = Arc::<[u8]>::from(vec![0x6d; 65]);
    let id = Arc::as_ptr(&root) as *const () as usize;
    assert_returned(
        domain
            .begin_binary_source(BinaryStorage::ordinary(root))
            .err()
            .unwrap(),
        FragmentBinarySourceRejection::GenerationExhausted,
        id,
    );
    assert_eq!(domain.lifecycle_snapshot(), Default::default());
    assert_eq!(manifest_domain.conservation(), Default::default());
    drop(manifest_owner);
}

#[test]
fn binary_forced_small_windows_and_cross_segment_loci_are_exact() {
    let vm = VmIdentityDomain::new();
    let (_manifest_owner, _manifest_domain, _fragment_owner, domain) = protocol(vm);

    for (storage, bit_len, expected_charge) in [
        (BinaryStorage::writable(256), 0, 256),
        (
            BinaryStorage::writable(64)
                .continue_writable(0, &[0x5a; 64], 512, 512)
                .unwrap(),
            512,
            64,
        ),
    ] {
        let source = domain
            .begin_binary_source(storage)
            .unwrap_or_else(|_| panic!("forced whole small owner must capture"));
        let mut builder = domain.begin_manifest().unwrap();
        builder
            .acquire(
                &source,
                SegmentId::new(1).unwrap(),
                WordOffset::new(4).unwrap(),
            )
            .unwrap();
        drop(source);
        let building = domain
            .begin_local(
                leased_binary_window_structural_proof(1, bit_len, 0),
                builder.seal(),
            )
            .unwrap();
        assert_eq!(
            domain
                .lifecycle_snapshot()
                .live_manifest_retained_binary_bytes,
            expected_charge
        );
        building.retire();
    }

    let source = domain
        .begin_binary_source(BinaryStorage::ordinary(Arc::from(vec![0; 65])))
        .unwrap_or_else(|_| panic!("large ordinary owner must capture"));
    let mut builder = domain.begin_manifest().unwrap();
    builder
        .acquire(
            &source,
            SegmentId::new(1).unwrap(),
            WordOffset::new(4).unwrap(),
        )
        .unwrap();
    builder
        .acquire(
            &source,
            SegmentId::new(2).unwrap(),
            WordOffset::new(4).unwrap(),
        )
        .unwrap();
    drop(source);
    let building = domain
        .begin_local(
            leased_binary_pair_structural_proof(1, 2, true),
            builder.seal(),
        )
        .unwrap();
    assert_eq!(
        domain
            .lifecycle_snapshot()
            .live_manifest_retained_binary_bytes,
        130
    );
    building.retire();

    let source = domain
        .begin_binary_source(BinaryStorage::ordinary(Arc::from(vec![0; 65])))
        .unwrap_or_else(|_| panic!("large ordinary owner must capture"));
    let mut builder = domain.begin_manifest().unwrap();
    builder
        .acquire(
            &source,
            SegmentId::new(1).unwrap(),
            WordOffset::new(4).unwrap(),
        )
        .unwrap();
    drop(source);
    let manifest = builder.seal();
    let report = manifest.retained_storage_report().unwrap();
    assert_eq!(
        report,
        (
            manifest
                .inner
                .retained_storage_report()
                .unwrap()
                .requested_bytes,
            1
        )
    );
    let building = domain
        .begin_local(aliased_leased_binary_structural_proof(), manifest)
        .unwrap();
    assert_eq!(
        domain
            .lifecycle_snapshot()
            .live_manifest_retained_binary_bytes,
        65
    );
    building.retire();
}

#[test]
fn binary_alias_manifest_join_uses_carrier_owner_extent_and_erases_representation() {
    let vm = VmIdentityDomain::new();
    let (_manifest_owner, _manifest_domain, _fragment_owner, domain) = protocol(vm);

    let storage =
        BinaryStorage::ordinary(Arc::from((0_u8..65).collect::<Vec<_>>().into_boxed_slice()));
    let source = domain
        .begin_binary_source(storage)
        .unwrap_or_else(|_| panic!("large ordinary owner must capture"));
    let mut builder = domain.begin_manifest().unwrap();
    builder
        .acquire(
            &source,
            SegmentId::new(1).unwrap(),
            WordOffset::new(9).unwrap(),
        )
        .unwrap();
    drop(source);
    let building = domain
        .begin_local(
            binary_alias_window_structural_proof(
                ObjectKind::BitBinary,
                513,
                7,
                ObjectKind::Binary,
                520,
                0,
            ),
            builder.seal(),
        )
        .unwrap();
    {
        let alias = building
            .backing
            .resolve_root(&building.backing.root_id(0).unwrap())
            .unwrap();
        let carrier = building
            .backing
            .resolve_root(&building.backing.root_id(1).unwrap())
            .unwrap();
        let alias = building.backing.joined_binary_semantic_view(alias).unwrap();
        let carrier = building
            .backing
            .joined_binary_semantic_view(carrier)
            .unwrap();
        assert_eq!(alias.kind(), ObjectKind::BitBinary);
        assert_eq!(alias.bit_len(), 513);
        assert_eq!(carrier.kind(), ObjectKind::Binary);
        assert_eq!(carrier.bit_len(), 520);
        assert_ne!(alias.chunk_bits(0), carrier.chunk_bits(0));
    }
    building.retire();

    let source = domain
        .begin_binary_source(BinaryStorage::ordinary(Arc::from(vec![0; 65])))
        .unwrap_or_else(|_| panic!("large ordinary owner must capture"));
    let mut builder = domain.begin_manifest().unwrap();
    builder
        .acquire(
            &source,
            SegmentId::new(1).unwrap(),
            WordOffset::new(9).unwrap(),
        )
        .unwrap();
    drop(source);
    domain
        .begin_local(
            binary_alias_window_structural_proof(
                ObjectKind::Binary,
                520,
                0,
                ObjectKind::BitBinary,
                513,
                7,
            ),
            builder.seal(),
        )
        .unwrap()
        .retire();

    for (storage, alias_bit_len, alias_bit_start) in [
        (BinaryStorage::ordinary(Arc::from(vec![0; 65])), 513, 8),
        (
            BinaryStorage::writable(3)
                .continue_writable(0, &[0; 3], 24, 24)
                .unwrap(),
            16,
            0,
        ),
    ] {
        let source = domain
            .begin_binary_source(storage)
            .unwrap_or_else(|_| panic!("alias owner must capture"));
        let mut builder = domain.begin_manifest().unwrap();
        builder
            .acquire(
                &source,
                SegmentId::new(1).unwrap(),
                WordOffset::new(9).unwrap(),
            )
            .unwrap();
        drop(source);
        let carrier_bit_len = if alias_bit_len == 16 { 24 } else { 513 };
        let carrier_bit_start = if alias_bit_len == 16 { 0 } else { 7 };
        assert_eq!(
            domain
                .begin_local(
                    binary_alias_window_structural_proof(
                        if alias_bit_len == 16 {
                            ObjectKind::Binary
                        } else {
                            ObjectKind::BitBinary
                        },
                        alias_bit_len,
                        alias_bit_start,
                        if alias_bit_len == 16 {
                            ObjectKind::Binary
                        } else {
                            ObjectKind::BitBinary
                        },
                        carrier_bit_len,
                        carrier_bit_start,
                    ),
                    builder.seal(),
                )
                .unwrap_err(),
            FragmentBuildRejection::BinaryManifestWindow
        );
    }
}

#[test]
fn copied_iovec_manifest_preserves_small_windows_and_checks_extent() {
    for (bytes, bit_start, bit_len, accepted) in
        [(332, 0, 31 * 8, true), (3, 8, 16, true), (3, 8, 24, false)]
    {
        let vm = VmIdentityDomain::new();
        let (_manifest_owner, _manifest_domain, _fragment_owner, domain) = protocol(vm.clone());
        let owner = BinaryOwnerLease::try_from_iovec_copied_bytes(vec![0x5a; bytes])
            .expect("the actual copied arena admits one retained owner");
        assert_eq!(owner.retained_byte_charge(), bytes);
        let source = FragmentBinarySourceGroup {
            owner: ContainedFragmentLeaseOwner::binary(owner),
            owner_generation: vm.mint_fragment_external_owner_generation().unwrap(),
            domain: Arc::downgrade(&domain.0),
        };
        let mut manifest = domain.begin_manifest().unwrap();
        manifest
            .acquire(
                &source,
                SegmentId::new(1).unwrap(),
                WordOffset::new(4).unwrap(),
            )
            .unwrap();
        drop(source);
        let result = domain.begin_local(
            leased_binary_window_structural_proof(1, bit_len, bit_start),
            manifest.seal(),
        );
        if accepted {
            result.unwrap().retire();
        } else {
            assert_eq!(
                result.unwrap_err(),
                FragmentBuildRejection::BinaryManifestWindow
            );
        }
    }
}

#[test]
fn native_small_and_bitbinary_manifest_windows_follow_exact_owner_extent() {
    let vm = VmIdentityDomain::new();
    let (_manifest_owner, _manifest_domain, _fragment_owner, domain) = protocol(vm);

    let source = domain
        .begin_binary_source(native_binary_storage(vec![0xa5; 3]))
        .unwrap_or_else(|_| panic!("whole small native owner must capture"));
    let mut builder = domain.begin_manifest().unwrap();
    builder
        .acquire(
            &source,
            SegmentId::new(1).unwrap(),
            WordOffset::new(4).unwrap(),
        )
        .unwrap();
    drop(source);
    domain
        .begin_local(
            leased_binary_window_structural_proof(1, 24, 0),
            builder.seal(),
        )
        .unwrap()
        .retire();

    for (bit_len, bit_start) in [(16, 0), (16, 8)] {
        let source = domain
            .begin_binary_source(native_binary_storage(vec![0xa5; 3]))
            .unwrap_or_else(|_| panic!("native owner capture is valid"));
        let mut builder = domain.begin_manifest().unwrap();
        builder
            .acquire(
                &source,
                SegmentId::new(1).unwrap(),
                WordOffset::new(4).unwrap(),
            )
            .unwrap();
        drop(source);
        assert_eq!(
            domain
                .begin_local(
                    leased_binary_window_structural_proof(1, bit_len, bit_start),
                    builder.seal(),
                )
                .unwrap_err(),
            FragmentBuildRejection::BinaryManifestWindow
        );
    }

    for (bit_len, bit_start, accepted) in [(513, 1, true), (513, 9, false)] {
        let source = domain
            .begin_binary_source(BinaryStorage::ordinary(Arc::from(vec![0x7c; 65])))
            .unwrap_or_else(|_| panic!("large ordinary owner must capture"));
        let mut builder = domain.begin_manifest().unwrap();
        builder
            .acquire(
                &source,
                SegmentId::new(1).unwrap(),
                WordOffset::new(4).unwrap(),
            )
            .unwrap();
        drop(source);
        let result = domain.begin_local(
            leased_window_structural_proof(
                ObjectKind::BitBinary,
                FragmentObjectShape::BitBinary,
                1,
                bit_len,
                bit_start,
            ),
            builder.seal(),
        );
        if accepted {
            result.unwrap().retire();
        } else {
            assert_eq!(
                result.unwrap_err(),
                FragmentBuildRejection::BinaryManifestWindow
            );
        }
    }
}

#[test]
fn manifest_join_storage_failure_retires_every_unregistered_owner() {
    let vm = VmIdentityDomain::new();
    let (_manifest_owner, manifest_domain, _fragment_owner, domain) = protocol(vm);
    let source = domain
        .begin_binary_source(BinaryStorage::ordinary(Arc::from(vec![0; 65])))
        .unwrap_or_else(|_| panic!("large ordinary owner must capture"));
    let mut builder = domain.begin_manifest().unwrap();
    builder
        .acquire(
            &source,
            SegmentId::new(1).unwrap(),
            WordOffset::new(4).unwrap(),
        )
        .unwrap();
    drop(source);
    arm_manifest_join_storage_fault();
    assert_eq!(
        domain
            .begin_local(leased_binary_structural_proof(1), builder.seal())
            .unwrap_err(),
        FragmentBuildRejection::ManifestStorage
    );
    assert_eq!(domain.lifecycle_snapshot(), Default::default());
    let conservation = manifest_domain.conservation();
    assert_eq!(conservation.acquired.binary, 1);
    assert_eq!(conservation.released.binary, 1);

    let source = domain
        .begin_binary_source(BinaryStorage::ordinary(Arc::from(vec![0; 65])))
        .unwrap_or_else(|_| panic!("large ordinary owner must capture"));
    let mut builder = domain.begin_manifest().unwrap();
    builder
        .acquire(
            &source,
            SegmentId::new(1).unwrap(),
            WordOffset::new(4).unwrap(),
        )
        .unwrap();
    drop(source);
    drop(builder);
    let conservation = manifest_domain.conservation();
    assert_eq!(conservation.acquired.binary, 2);
    assert_eq!(conservation.released.binary, 2);
}

#[test]
fn shared_binary_manifest_releases_only_with_the_final_backing_owner() {
    let vm = VmIdentityDomain::new();
    let (_manifest_owner, manifest_domain, _fragment_owner, domain) = protocol(vm);
    let source = domain
        .begin_binary_source(BinaryStorage::ordinary(Arc::from(vec![0; 65])))
        .unwrap_or_else(|_| panic!("large ordinary owner must capture"));
    let mut builder = domain.begin_manifest().unwrap();
    builder
        .acquire(
            &source,
            SegmentId::new(1).unwrap(),
            WordOffset::new(4).unwrap(),
        )
        .unwrap();
    drop(source);
    let shared = domain
        .begin_local(aliased_leased_binary_structural_proof(), builder.seal())
        .unwrap()
        .seal()
        .unwrap()
        .into_shared()
        .unwrap();
    let roots = shared.publish_roots().unwrap();
    let root = roots.get(0).unwrap().clone();
    assert_eq!(manifest_domain.conservation().released.binary, 0);
    drop(roots);
    drop(shared);
    assert_eq!(manifest_domain.conservation().released.binary, 0);
    assert_eq!(domain.lifecycle_snapshot().live_registrations, 1);
    drop(root);
    assert_eq!(manifest_domain.conservation().released.binary, 1);
    let snapshot = domain.lifecycle_snapshot();
    assert_eq!(snapshot.live_registrations, 0);
    assert_eq!(snapshot.live_manifest_requested_bytes, 0);
    assert_eq!(snapshot.live_manifest_retained_binary_bytes, 0);
    assert_eq!(snapshot.retirements, 1);
}

#[test]
fn retained_binary_visit_charges_one_leaf_before_yielding() {
    #[derive(Default)]
    struct Capture {
        leaves: usize,
    }
    impl OwnedTermBoundedVisitor for Capture {
        type Error = core::convert::Infallible;
        fn visit(&mut self, _: OwnedTermBoundedVisitEvent) -> Result<(), Self::Error> {
            panic!("captured binary must not emit ordinary binary events")
        }
        fn wants_retained_binary(&self) -> bool {
            true
        }
        fn wants_retained_binary_with_source_geometry(
            &self,
            byte_aligned: bool,
            bit_len: u64,
        ) -> bool {
            assert!(byte_aligned);
            assert_eq!(bit_len, 8);
            self.wants_retained_binary()
        }
        fn retain_binary(
            &mut self,
            range: crate::RetainedBinaryRange,
        ) -> Result<bool, Self::Error> {
            assert_eq!(range.bit_len(), 8);
            self.leaves += 1;
            Ok(true)
        }
    }
    let vm = VmIdentityDomain::new();
    let (_manifest_owner, _manifest_domain, _fragment_owner, domain) = protocol(vm);
    let source = domain
        .begin_local(
            inline_binary_structural_proof(),
            domain.empty_local_manifest().unwrap(),
        )
        .unwrap()
        .seal()
        .unwrap()
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let mut cursor = OwnedTermVisitCursor::new(source);
    cursor.reserve_work_capacity(2).unwrap();
    let mut capture = Capture::default();
    assert_eq!(
        cursor.resume(&mut capture, 1).unwrap(),
        OwnedTermVisitCursorProgress::Pending { work_charged: 1 }
    );
    assert_eq!(capture.leaves, 1);
    assert_eq!(
        cursor.resume(&mut capture, 1).unwrap(),
        OwnedTermVisitCursorProgress::Ready { work_charged: 0 }
    );
    assert_eq!(capture.leaves, 1);
}

#[test]
fn diagnostic_visit_omits_inline_binary_and_repeats_shared_lease_occurrences() {
    #[derive(Default)]
    struct Observer {
        binaries: Vec<Option<BinaryRefcInfo>>,
        events: usize,
    }

    impl OwnedTermBoundedVisitor for Observer {
        type Error = core::convert::Infallible;

        fn visit(&mut self, event: OwnedTermBoundedVisitEvent) -> Result<(), Self::Error> {
            self.events += 1;
            if let OwnedTermBoundedVisitEvent::BeginBinary { refc_info, .. } = event {
                self.binaries.push(refc_info);
            }
            Ok(())
        }
    }

    fn observe(source: OwnedTerm) -> Observer {
        let mut cursor = OwnedTermVisitCursor::new_for_diagnostic_observation(source);
        let mut observer = Observer::default();
        loop {
            match cursor.resume(&mut observer, 1).unwrap() {
                OwnedTermVisitCursorProgress::Pending { .. } => {}
                OwnedTermVisitCursorProgress::NeedCapacity { required, .. } => {
                    cursor.reserve_work_capacity(required).unwrap();
                }
                OwnedTermVisitCursorProgress::Ready { .. } => break,
            }
        }
        drop(cursor);
        observer
    }

    let vm = VmIdentityDomain::new();
    let (_manifest_owner, _manifest_domain, _fragment_owner, domain) = protocol(vm);
    let inline = domain
        .begin_local(
            inline_binary_structural_proof(),
            domain.empty_local_manifest().unwrap(),
        )
        .unwrap()
        .seal()
        .unwrap()
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let inline = observe(inline);
    assert_eq!(inline.binaries, [None]);
    assert_eq!(inline.events, 2);

    let bytes: Arc<[u8]> = Arc::from(vec![0x5a; 65]);
    let source = domain
        .begin_binary_source(BinaryStorage::ordinary(Arc::clone(&bytes)))
        .unwrap_or_else(|_| panic!("large ordinary owner must capture"));
    let mut builder = domain.begin_manifest().unwrap();
    builder
        .acquire(
            &source,
            SegmentId::new(1).unwrap(),
            WordOffset::new(4).unwrap(),
        )
        .unwrap();
    drop(source);
    let mut occurrences = domain
        .begin_local(aliased_leased_binary_structural_proof(), builder.seal())
        .unwrap()
        .seal()
        .unwrap()
        .into_owned_roots()
        .unwrap()
        .into_terms();
    let first = observe(occurrences.next().unwrap());
    let second = observe(occurrences.next().unwrap());
    assert!(occurrences.next().is_none());
    assert_eq!(first.events, 2, "binary bytes are not diagnostic events");
    assert_eq!(second.events, 2, "shared bytes are not replayed");
    let [Some(first)] = first.binaries.as_slice() else {
        panic!("the first retained occurrence must expose one descriptor")
    };
    let [Some(second)] = second.binaries.as_slice() else {
        panic!("the shared occurrence must expose one descriptor")
    };
    assert_eq!(first.id, second.id);
    assert_eq!(first.size, 65);
    assert_eq!(first.refcount, second.refcount);
    assert_eq!(first.id, Arc::as_ptr(&bytes) as *const () as usize);
}

#[test]
fn terminal_binary_share_rejection_releases_the_carrier_once() {
    let vm = VmIdentityDomain::new();
    let runtime_owner = VmIdentityRuntimeOwner::new(vm.clone());
    let (_manifest_owner, manifest_domain, _fragment_owner, domain) = protocol(vm);
    let source = domain
        .begin_binary_source(BinaryStorage::ordinary(Arc::from(vec![0; 65])))
        .unwrap_or_else(|_| panic!("large ordinary owner must capture"));
    let mut builder = domain.begin_manifest().unwrap();
    builder
        .acquire(
            &source,
            SegmentId::new(1).unwrap(),
            WordOffset::new(4).unwrap(),
        )
        .unwrap();
    drop(source);
    let sealed = domain
        .begin_local(leased_binary_structural_proof(1), builder.seal())
        .unwrap()
        .seal()
        .unwrap();
    drop(runtime_owner);
    assert_eq!(
        sealed.into_shared().unwrap_err(),
        FragmentShareRejection::VmTerminal
    );
    assert_eq!(manifest_domain.conservation().released.binary, 1);
    let snapshot = domain.lifecycle_snapshot();
    assert_eq!(snapshot.share_vm_terminal_rejections, 1);
    assert_eq!(snapshot.live_registrations, 0);
    assert_eq!(snapshot.retirements, 1);
}

#[test]
fn shared_binary_final_drop_contains_hostile_carrier_panic_and_finishes_retirement() {
    let vm = VmIdentityDomain::new();
    let (_manifest_owner, manifest_domain, _fragment_owner, domain) = protocol(vm);
    let source = domain
        .begin_binary_source(BinaryStorage::ordinary(Arc::from(vec![0; 65])))
        .unwrap_or_else(|_| panic!("large ordinary owner must capture"));
    let mut builder = domain.begin_manifest().unwrap();
    builder
        .acquire(
            &source,
            SegmentId::new(1).unwrap(),
            WordOffset::new(4).unwrap(),
        )
        .unwrap();
    builder
        .acquire(
            &source,
            SegmentId::new(2).unwrap(),
            WordOffset::new(4).unwrap(),
        )
        .unwrap();
    drop(source);
    let shared = domain
        .begin_local(
            leased_binary_pair_structural_proof(1, 2, true),
            builder.seal(),
        )
        .unwrap()
        .seal()
        .unwrap()
        .into_shared()
        .unwrap();
    let payload_drops = Arc::new(AtomicU64::new(0));
    arm_contained_binary_owner_drop_fault(Arc::clone(&payload_drops));
    drop(shared);
    assert_eq!(payload_drops.load(Ordering::Relaxed), 0);
    assert_eq!(manifest_domain.conservation().released.binary, 2);
    let snapshot = domain.lifecycle_snapshot();
    assert_eq!(snapshot.live_registrations, 0);
    assert_eq!(snapshot.live_manifest_retained_binary_bytes, 0);
    assert_eq!(snapshot.retirements, 1);
}

fn multi_root_structural_proof() -> (
    ValidatedFragmentStorageProof,
    StructuralFragmentSealReport,
    Weak<()>,
) {
    let proof = execution_word_proof();
    let segment_id = SegmentId::new(1).unwrap();
    let tuple_offset = WordOffset::new(0).unwrap();
    let cons_offset = WordOffset::new(1).unwrap();
    let words = vec![
        proof.fragment_header(ObjectKind::Tuple, 0).unwrap(),
        proof.fragment_nil(),
        proof.fragment_nil(),
    ];
    let starts = vec![
        proof.fragment_object_start(tuple_offset, FragmentObjectShape::Tuple),
        proof.fragment_object_start(cons_offset, FragmentObjectShape::Cons),
    ];
    let segment =
        proof.structural_fragment_segment(segment_id, WordCount::new(3).unwrap(), words, starts);
    let roots = vec![
        proof.fragment_root_location(FragmentRootShape::Boxed, segment_id, tuple_offset),
        proof.fragment_root_location(FragmentRootShape::Cons, segment_id, cons_offset),
    ];
    let mut candidate = proof.fragment_storage_seal_candidate(vec![segment], roots);
    let drop_probe = Arc::new(());
    let weak = Arc::downgrade(&drop_probe);
    candidate.install_drop_probe(drop_probe);
    let (proof, report) = candidate.seal().unwrap().into_parts();
    (proof, report, weak)
}

fn aliased_multi_root_structural_proof() -> (
    ValidatedFragmentStorageProof,
    StructuralFragmentSealReport,
    Weak<()>,
) {
    let proof = execution_word_proof();
    let segment_id = SegmentId::new(1).unwrap();
    let tuple_offset = WordOffset::new(0).unwrap();
    let cons_offset = WordOffset::new(2).unwrap();
    let words = vec![
        proof.fragment_header(ObjectKind::Tuple, 1).unwrap(),
        proof.fragment_local(
            super::super::FragmentReferenceKind::Cons,
            segment_id,
            cons_offset,
        ),
        proof.fragment_small(29).unwrap(),
        proof.fragment_nil(),
    ];
    let starts = vec![
        proof.fragment_object_start(tuple_offset, FragmentObjectShape::Tuple),
        proof.fragment_object_start(cons_offset, FragmentObjectShape::Cons),
    ];
    let segment =
        proof.structural_fragment_segment(segment_id, WordCount::new(4).unwrap(), words, starts);
    let roots = vec![
        proof.fragment_root_location(FragmentRootShape::Boxed, segment_id, tuple_offset),
        proof.fragment_root_location(FragmentRootShape::Cons, segment_id, cons_offset),
    ];
    let mut candidate = proof.fragment_storage_seal_candidate(vec![segment], roots);
    let drop_probe = Arc::new(());
    let weak = Arc::downgrade(&drop_probe);
    candidate.install_drop_probe(drop_probe);
    let (proof, report) = candidate.seal().unwrap().into_parts();
    (proof, report, weak)
}

fn protocol(
    vm: VmIdentityDomain,
) -> (
    ExternalManifestVmOwner,
    ExternalManifestDomain,
    FragmentVmOwner,
    FragmentVmDomain,
) {
    let (manifest_owner, manifest_domain) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
    let (fragment_owner, fragment_domain) =
        FragmentVmOwner::new(vm, manifest_domain.clone()).unwrap();
    (
        manifest_owner,
        manifest_domain,
        fragment_owner,
        fragment_domain,
    )
}

struct TestBinaryNativeAllocation {
    bytes: Box<[u8]>,
    reference: crate::Ref,
}

impl crate::NativeResourceAllocationManifest for TestBinaryNativeAllocation {
    fn orig_size_bytes(&self) -> usize {
        self.bytes.len()
    }

    fn reference(&self) -> &crate::Ref {
        &self.reference
    }

    fn value_type_id(&self) -> std::any::TypeId {
        std::any::TypeId::of::<Self>()
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

fn native_binary_storage(bytes: Vec<u8>) -> BinaryStorage {
    let allocation =
        crate::NativeResourceAllocationLease::from_manifest(Arc::new(TestBinaryNativeAllocation {
            bytes: bytes.into_boxed_slice(),
            reference: crate::Ref::external(
                erly_symbols::Ref::new(erly_symbols::Atom::known("nonode@nohost"), 0, &[91, 0, 0])
                    .unwrap(),
            ),
        }));
    let lease = crate::NativeResourceBinaryLease::from_selector(allocation, |manifest| {
        &manifest
            .as_any()
            .downcast_ref::<TestBinaryNativeAllocation>()
            .unwrap()
            .bytes
    });
    BinaryStorage::native_resource(lease)
}

fn sealed(domain: &FragmentVmDomain) -> (SealedUniqueFragment, Weak<()>) {
    let (proof, _report, weak) = structural_proof();
    let manifest = domain.empty_local_manifest().unwrap();
    let building = domain.begin_local(proof, manifest).unwrap();
    (building.seal().unwrap(), weak)
}

#[test]
fn fragment_root_group_resolves_after_owner_moves_and_retires_as_one_unit() {
    fn assert_durable_root<T: Clone + Send + Sync>() {}
    fn assert_transferable_group<T: Send + Sync>() {}
    fn move_owner(owner: SealedUniqueFragment) -> SealedUniqueFragment {
        owner
    }

    assert_durable_root::<RootId>();
    assert_transferable_group::<RootGroup>();
    let vm = VmIdentityDomain::new();
    let (_manifest_owner, manifest_domain, _fragment_owner, fragment_domain) = protocol(vm);
    let (proof, report, weak) = multi_root_structural_proof();
    assert_eq!(report.payload_words_copied, 0);
    assert_eq!(report.references_swizzled, 0);
    assert_eq!(report.root_count, 2);
    let expected_bytes = proof.retained_requested_bytes().unwrap();
    let expected_allocations = proof.retained_requested_allocations().unwrap();
    let manifest = fragment_domain.empty_local_manifest().unwrap();
    let sealed = fragment_domain
        .begin_local(proof, manifest)
        .unwrap()
        .seal()
        .unwrap();
    assert_eq!(sealed.backing.retained_requested_bytes(), expected_bytes);
    assert_eq!(
        sealed.backing.retained_requested_allocations(),
        expected_allocations
    );
    assert_eq!(sealed.backing.root_group.roots.count().get(), 2);
    let boxed_id = sealed.backing.root_group.root_id(0).unwrap();
    let cons_id = sealed.backing.root_group.root_id(1).unwrap();

    let sealed = move_owner(sealed);
    let boxed = sealed.backing.resolve_root(&boxed_id).unwrap();
    assert_eq!(boxed.compact_coordinate().unwrap(), 0);
    assert_eq!(boxed.shape(), FragmentObjectShape::Tuple);
    let cons = sealed.backing.resolve_root(&cons_id).unwrap();
    assert_eq!(cons.compact_coordinate().unwrap(), 1);
    assert_eq!(cons.shape(), FragmentObjectShape::Cons);
    assert_eq!(
        fragment_domain
            .lifecycle_snapshot()
            .live_backing_requested_bytes,
        expected_bytes
    );
    assert_eq!(
        fragment_domain
            .lifecycle_snapshot()
            .live_backing_requested_allocations,
        expected_allocations
    );
    assert!(weak.upgrade().is_some());

    sealed.retire();
    let snapshot = fragment_domain.lifecycle_snapshot();
    assert_eq!(snapshot.live_backing_requested_bytes, 0);
    assert_eq!(snapshot.live_backing_requested_allocations, 0);
    assert_eq!(snapshot.live_registrations, 0);
    assert_eq!(snapshot.retirements, 1);
    assert_eq!(manifest_domain.conservation().retired_manifests, 1);
    assert!(weak.upgrade().is_none());
    assert!(boxed_id.domain.upgrade().is_some());
    assert!(cons_id.domain.upgrade().is_some());
}

#[test]
fn root_identity_rejects_wrong_groups_and_internal_forgery_before_projection() {
    let vm = VmIdentityDomain::new();
    let (_manifest_owner, _manifest_domain, _fragment_owner, fragment_domain) = protocol(vm);
    let (first, _) = sealed(&fragment_domain);
    let (second, _) = sealed(&fragment_domain);
    let mut first_root = first.backing.root_group.root_id(0).unwrap();
    first_root.selector = RootId::declared_selector(NonZeroU32::new(u32::MAX).unwrap());
    assert_eq!(
        second.backing.resolve_root(&first_root),
        Err(RootResolutionRejection::GenerationMismatch)
    );

    let other_vm = VmIdentityDomain::new();
    let (_other_manifest_owner, _, _other_fragment_owner, other_domain) = protocol(other_vm);
    let (other, _) = sealed(&other_domain);
    assert_eq!(
        first.identity().fragment_generation(),
        other.identity().fragment_generation()
    );
    let mut other_root = other.backing.root_group.root_id(0).unwrap();
    other_root.selector = RootId::declared_selector(NonZeroU32::new(u32::MAX).unwrap());
    assert_eq!(
        first.backing.resolve_root(&other_root),
        Err(RootResolutionRejection::DomainMismatch)
    );

    let mut forged_ordinal = first.backing.root_group.root_id(0).unwrap();
    forged_ordinal.selector = RootId::declared_selector(NonZeroU32::new(2).unwrap());
    assert_eq!(
        first.backing.resolve_root(&forged_ordinal),
        Err(RootResolutionRejection::UnknownRoot)
    );

    first.retire();
    second.retire();
    other.retire();
}

#[test]
fn retained_resolution_rechecks_exact_start_and_shape() {
    let vm = VmIdentityDomain::new();
    let (_manifest_owner, _manifest_domain, _fragment_owner, fragment_domain) = protocol(vm);
    let (proof, _report, _) = multi_root_structural_proof();
    let manifest = fragment_domain.empty_local_manifest().unwrap();
    let mut sealed = fragment_domain
        .begin_local(proof, manifest)
        .unwrap()
        .seal()
        .unwrap();
    let root = sealed.backing.root_group.root_id(0).unwrap();
    let forged = execution_word_proof().fragment_root_location(
        FragmentRootShape::Boxed,
        SegmentId::new(1).unwrap(),
        WordOffset::new(1).unwrap(),
    );
    sealed
        .backing
        .root_group
        .roots
        .replace_location(NonZeroU32::new(1).unwrap(), forged)
        .unwrap();
    assert_eq!(
        sealed.backing.resolve_root(&root),
        Err(RootResolutionRejection::InvalidTarget)
    );
    sealed.retire();
}

#[test]
fn stale_root_id_keeps_neither_domain_state_nor_backing_alive() {
    let vm = VmIdentityDomain::new();
    let (manifest_owner, manifest_domain, fragment_owner, fragment_domain) = protocol(vm);
    let (sealed, backing_probe) = sealed(&fragment_domain);
    let stale = sealed.backing.root_group.root_id(0).unwrap();
    let domain_probe = stale.domain.clone();

    sealed.retire();
    drop(fragment_domain);
    drop(fragment_owner);
    drop(manifest_domain);
    drop(manifest_owner);

    assert!(backing_probe.upgrade().is_none());
    assert!(domain_probe.upgrade().is_none());
    assert!(stale.domain.upgrade().is_none());
}

#[test]
fn full_locus_shared_lifecycle_does_not_depend_on_compact_attachment_view() {
    let vm = VmIdentityDomain::new();
    let (_manifest_owner, manifest_domain, _fragment_owner, fragment_domain) = protocol(vm);
    let word_proof = execution_word_proof();
    let mut segments = Vec::new();
    let mut roots = Vec::new();
    for raw_id in 1..=513 {
        let segment_id = SegmentId::new(raw_id).unwrap();
        let offset = WordOffset::new(0).unwrap();
        segments.push(word_proof.structural_fragment_segment(
            segment_id,
            WordCount::new(1).unwrap(),
            vec![word_proof.fragment_header(ObjectKind::Tuple, 0).unwrap()],
            vec![word_proof.fragment_object_start(offset, FragmentObjectShape::Tuple)],
        ));
        roots.push(word_proof.fragment_root_location(FragmentRootShape::Boxed, segment_id, offset));
    }
    let mut candidate = word_proof.fragment_storage_seal_candidate(segments, roots);
    let probe = Arc::new(());
    let weak = Arc::downgrade(&probe);
    candidate.install_drop_probe(probe);
    let (proof, report) = candidate.seal().unwrap().into_parts();
    assert_eq!(report.segments_checked, 513);
    assert_eq!(report.roots_checked, 513);
    let manifest = fragment_domain.empty_local_manifest().unwrap();

    let shared = fragment_domain
        .begin_local(proof, manifest)
        .unwrap()
        .seal()
        .unwrap()
        .into_shared()
        .unwrap();
    let roots = shared.publish_roots().unwrap();
    let far = roots.get(512).unwrap().resolve().unwrap();
    assert_eq!(far.segment(), 513);
    assert_eq!(far.word_offset(), 0);
    assert_eq!(far.shape(), FragmentObjectShape::Tuple);
    assert_eq!(
        far.compact_coordinate(),
        Err(FragmentProjectionRejection::CoordinateOutsideBacking)
    );
    assert!(weak.upgrade().is_some());
    assert_eq!(fragment_domain.lifecycle_snapshot().builds, 1);
    assert_eq!(fragment_domain.lifecycle_snapshot().seals, 1);
    assert_eq!(fragment_domain.lifecycle_snapshot().shares, 1);
    drop(roots);
    drop(shared);
    assert!(weak.upgrade().is_none());
    assert_eq!(fragment_domain.lifecycle_snapshot().retirements, 1);
    assert_eq!(fragment_domain.lifecycle_snapshot().live_registrations, 0);
    assert_eq!(manifest_domain.conservation().retired_manifests, 1);
}

#[test]
fn boxed_numerics_use_the_existing_shared_owner_and_final_terminal() {
    let vm = VmIdentityDomain::new();
    let (_manifest_owner, manifest_domain, _fragment_owner, fragment_domain) = protocol(vm);
    let proof = execution_word_proof();
    let segment_id = SegmentId::new(1).unwrap();
    let words = vec![
        proof.fragment_header(ObjectKind::Float, 1).unwrap(),
        proof.fragment_float_payload(-0.0).unwrap(),
        proof.fragment_header(ObjectKind::BigInt, 3).unwrap(),
        proof.fragment_bigint_sign(FragmentBigIntSign::Negative),
        proof.fragment_bigint_limb(9),
        proof.fragment_bigint_limb(1),
    ];
    let starts = vec![
        proof.fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Float),
        proof.fragment_object_start(WordOffset::new(2).unwrap(), FragmentObjectShape::BigInt),
    ];
    let segment = proof.structural_fragment_segment(
        segment_id,
        WordCount::new(u64::try_from(words.len()).unwrap()).unwrap(),
        words,
        starts,
    );
    let roots = vec![
        proof.fragment_root_location(
            FragmentRootShape::Boxed,
            segment_id,
            WordOffset::new(0).unwrap(),
        ),
        proof.fragment_root_location(
            FragmentRootShape::Boxed,
            segment_id,
            WordOffset::new(2).unwrap(),
        ),
    ];
    let (storage, report) = proof
        .fragment_storage_seal_candidate(vec![segment], roots)
        .seal()
        .unwrap()
        .into_parts();
    assert_eq!(report.objects_indexed, 2);
    assert_eq!(report.fields_decoded, 0);
    assert_eq!(report.local_edges_validated, 0);

    let shared = fragment_domain
        .begin_local(storage, fragment_domain.empty_local_manifest().unwrap())
        .unwrap()
        .seal()
        .unwrap()
        .into_shared()
        .unwrap();
    let roots = shared.publish_roots().unwrap();
    match roots.get(0).unwrap().numeric_projection().unwrap() {
        FragmentNumericProjection::FloatBits(bits) => {
            assert_eq!(bits, (-0.0_f64).to_bits());
        }
        FragmentNumericProjection::BigInt { .. } => panic!("expected float root"),
    }
    match roots.get(1).unwrap().numeric_projection().unwrap() {
        FragmentNumericProjection::BigInt { sign, limbs } => {
            assert_eq!(sign, FragmentBigIntSign::Negative);
            assert_eq!(limbs.len(), 2);
            assert_eq!(limbs.get(0), Some(9));
            assert_eq!(limbs.get(1), Some(1));
        }
        FragmentNumericProjection::FloatBits(_) => panic!("expected bignum root"),
    }
    assert_eq!(fragment_domain.lifecycle_snapshot().live_registrations, 1);
    drop(roots);
    drop(shared);
    assert_eq!(fragment_domain.lifecycle_snapshot().retirements, 1);
    assert_eq!(fragment_domain.lifecycle_snapshot().live_registrations, 0);
    assert_eq!(manifest_domain.conservation().retired_manifests, 1);
}

#[test]
fn unique_path_retires_storage_manifest_and_registration_exactly_once() {
    fn assert_transfer_state<T: Send + Sync>() {}
    assert_transfer_state::<SealedUniqueFragment>();

    let vm = VmIdentityDomain::new();
    let (_manifest_owner, manifest_domain, _fragment_owner, fragment_domain) = protocol(vm.clone());
    let (proof, backing_requested_bytes, backing_requested_allocations, weak) = {
        let (proof, report, weak) = structural_proof();
        assert_eq!(std::mem::size_of_val(&report), 592);
        assert_eq!(report.payload_words_copied, 0);
        assert_eq!(report.references_swizzled, 0);
        let backing_requested_bytes = proof.retained_requested_bytes().unwrap();
        let backing_requested_allocations = proof.retained_requested_allocations().unwrap();
        (
            proof,
            backing_requested_bytes,
            backing_requested_allocations,
            weak,
        )
    };
    let manifest = fragment_domain.empty_local_manifest().unwrap();
    assert!(manifest.is_empty());
    let manifest_generation = manifest.generation();

    let building = fragment_domain.begin_local(proof, manifest).unwrap();
    let snapshot = fragment_domain.lifecycle_snapshot();
    assert_eq!(snapshot.builds, 1);
    assert_eq!(snapshot.live_registrations, 1);
    assert_eq!(
        snapshot.live_backing_requested_bytes,
        backing_requested_bytes
    );
    assert_eq!(
        snapshot.live_backing_requested_allocations,
        backing_requested_allocations
    );
    assert!(weak.upgrade().is_some());

    let sealed = building.seal().unwrap();
    assert_eq!(sealed.identity().manifest_generation(), manifest_generation);

    let snapshot = fragment_domain.lifecycle_snapshot();
    assert_eq!(snapshot.seals, 1);
    assert_eq!(snapshot.retirements, 0);
    assert_eq!(snapshot.live_registrations, 1);
    sealed.retire();

    let snapshot = fragment_domain.lifecycle_snapshot();
    assert_eq!(snapshot.retirements, 1);
    assert_eq!(snapshot.live_registrations, 0);
    assert_eq!(snapshot.live_backing_requested_bytes, 0);
    assert_eq!(snapshot.live_backing_requested_allocations, 0);
    assert!(weak.upgrade().is_none());
    let conservation = manifest_domain.conservation();
    assert_eq!(conservation.retired_manifests, 1);
    assert_eq!(conservation.acquired.total(), 0);
    assert_eq!(conservation.released.total(), 0);
    assert!(conservation.conserves());
    assert!(conservation.is_fully_released());
}

#[test]
fn shared_root_capabilities_preserve_exact_owner_and_root_identity() {
    fn assert_shared<T: Clone + Send + Sync>() {}
    fn assert_group<T: Send + Sync>() {}

    assert_shared::<SharedImmutableFragment>();
    assert_shared::<SharedFragmentRoot>();
    assert_group::<SharedFragmentRootGroup>();

    let vm = VmIdentityDomain::new();
    let (_manifest_owner, manifest_domain, _fragment_owner, fragment_domain) = protocol(vm);
    let (proof, report, weak) = multi_root_structural_proof();
    assert_eq!(report.root_count, 2);
    let manifest = fragment_domain.empty_local_manifest().unwrap();
    let sealed = fragment_domain
        .begin_local(proof, manifest)
        .unwrap()
        .seal()
        .unwrap();
    let identity = sealed.identity();

    let shared = sealed.into_shared().unwrap();
    assert_eq!(shared.identity(), identity);
    assert_eq!(shared.strong_count(), 1);
    let roots = shared.publish_roots().unwrap();
    assert_eq!(roots.len(), 2);
    assert!(!roots.is_empty());
    assert_eq!(shared.strong_count(), 3);

    let boxed = roots.get(0).unwrap();
    assert_eq!(boxed.fragment_identity(), identity);
    assert!(Arc::ptr_eq(&boxed.fragment.backing, &shared.backing));
    assert!(Weak::ptr_eq(
        &boxed.root.domain,
        &shared.backing.root_group.domain
    ));
    assert_eq!(boxed.root.declared_ordinal().unwrap().get(), 1);
    assert_eq!(boxed.resolve().unwrap().compact_coordinate().unwrap(), 0);
    assert_eq!(boxed.resolve().unwrap().shape(), FragmentObjectShape::Tuple);
    let cons = roots.get(1).unwrap();
    assert_eq!(cons.fragment_identity(), identity);
    assert!(Arc::ptr_eq(&cons.fragment.backing, &shared.backing));
    assert!(Weak::ptr_eq(
        &cons.root.domain,
        &shared.backing.root_group.domain
    ));
    assert_eq!(cons.root.declared_ordinal().unwrap().get(), 2);
    assert_eq!(cons.resolve().unwrap().compact_coordinate().unwrap(), 1);
    assert_eq!(cons.resolve().unwrap().shape(), FragmentObjectShape::Cons);

    let boxed_clone = boxed.clone();
    assert_eq!(shared.strong_count(), 4);
    assert_eq!(
        boxed_clone.root_id().generation,
        identity.fragment_generation()
    );
    drop(boxed_clone);
    assert_eq!(shared.strong_count(), 3);
    drop(roots);
    assert_eq!(shared.strong_count(), 1);
    assert!(weak.upgrade().is_some());
    assert_eq!(fragment_domain.lifecycle_snapshot().retirements, 0);
    assert_eq!(manifest_domain.conservation().retired_manifests, 0);

    drop(shared);
    assert!(weak.upgrade().is_none());
    assert_eq!(fragment_domain.lifecycle_snapshot().retirements, 1);
    assert_eq!(manifest_domain.conservation().retired_manifests, 1);
}

#[test]
fn owned_term_preserves_portable_atom_identity_and_one_shared_root_cohort() {
    fn assert_owned<T: Clone + Send + Sync>() {}
    assert_owned::<OwnedTerm>();

    let canonical = erly_symbols::Atom::from_utf8(b"owned_atom").unwrap();
    let source = AtomIndex::pack(canonical.clone(), 7, 3);
    let destination = AtomIndex::pack(canonical.clone(), 91, 8);
    assert_ne!(source.index(), destination.index());
    let portable = OwnedTerm::portable_atom(source.atom().clone());
    let OwnedTermStorage::Inline(stored) = &portable.storage else {
        panic!("a portable atom is not a Fragment or packed VM index")
    };
    assert_eq!(stored.as_atom(), Some(destination.atom()));

    let vm = VmIdentityDomain::new();
    let (_manifest_owner, manifest_domain, _fragment_owner, fragment_domain) = protocol(vm);
    let (proof, report, weak) = aliased_multi_root_structural_proof();
    assert_eq!(report.root_count, 2);
    let sealed = fragment_domain
        .begin_local(proof, fragment_domain.empty_local_manifest().unwrap())
        .unwrap()
        .seal()
        .unwrap();
    let before = fragment_domain.lifecycle_snapshot();
    let cohort = sealed.into_owned_roots().unwrap();
    assert_eq!(cohort.len(), 2);
    let mut roots = cohort.into_terms();
    let first = roots.next().unwrap();
    let second = roots.next().unwrap();
    assert!(roots.next().is_none());
    assert!(first.shares_fragment_backing_with(&second));
    let (OwnedTermStorage::FragmentRoot(tuple_root), OwnedTermStorage::FragmentRoot(cons_root)) =
        (&first.storage, &second.storage)
    else {
        panic!("the complete compound cohort must retain both Fragment roots")
    };
    let (backing, tuple) = tuple_root.projection().unwrap();
    let fields = backing.object_fields(tuple).unwrap();
    let [field] = fields else {
        panic!("the owned tuple must retain one field")
    };
    let DecodedFragmentStorageWord::Local(reference) = field.decode().unwrap() else {
        panic!("the owned tuple field must retain its local cons edge")
    };
    assert_eq!(
        backing.resolve_reference(reference).unwrap(),
        cons_root.resolve().unwrap()
    );
    let first_clone = first.clone();
    drop(first);
    drop(second);
    assert!(weak.upgrade().is_some());
    assert_eq!(
        fragment_domain.lifecycle_snapshot().retirements,
        before.retirements
    );
    drop(first_clone);
    assert!(weak.upgrade().is_none());
    let after = fragment_domain.lifecycle_snapshot();
    assert_eq!(after.retirements, before.retirements + 1);
    assert_eq!(manifest_domain.conservation().retired_manifests, 1);
}

#[test]
fn owned_term_role_selection_keeps_exact_source_and_same_backing_children() {
    use crate::OwnedTermRolePath;

    let vm = VmIdentityDomain::new();
    let (_manifest_owner, manifest_domain, _fragment_owner, fragment_domain) = protocol(vm);
    let (proof, _report, weak) = aliased_multi_root_structural_proof();
    let sealed = fragment_domain
        .begin_local(proof, fragment_domain.empty_local_manifest().unwrap())
        .unwrap()
        .seal()
        .unwrap();
    let cohort = sealed.into_owned_roots().unwrap();
    let mut roots = cohort.into_terms();
    let source = roots.next().unwrap();
    let declared_child = roots.next().unwrap();
    drop(roots);

    let selection = source
        .select_same_backing_roles(
            vec![
                OwnedTermRolePath::root(),
                OwnedTermRolePath::root().tuple_field(0).unwrap(),
            ]
            .into_boxed_slice(),
        )
        .unwrap();
    assert_eq!(selection.len(), 2);
    let mut roles = selection.into_roles().into_iter();
    let returned_source = roles.next().unwrap();
    let selected_child = roles.next().unwrap();
    assert!(roles.next().is_none());
    assert!(returned_source.shares_fragment_backing_with(&selected_child));
    let OwnedTermStorage::FragmentRoot(selected_root) = &selected_child.storage else {
        panic!("a compound child must retain one same-backing root")
    };
    assert_eq!(
        selected_root.resolve().unwrap(),
        match &declared_child.storage {
            OwnedTermStorage::FragmentRoot(root) => root.resolve().unwrap(),
            OwnedTermStorage::PersistentTermValue(source) => source.root.resolve().unwrap(),
            OwnedTermStorage::Inline(_) => panic!("the declared child is compound"),
            OwnedTermStorage::PersistentMap(_) =>
                panic!("the declared child belongs to a Fragment"),
        }
    );

    let expected_owner = returned_source.clone();
    let failure = returned_source
        .select_same_backing_roles(
            vec![OwnedTermRolePath::root().tuple_field(9).unwrap()].into_boxed_slice(),
        )
        .unwrap_err();
    assert_eq!(
        failure.rejection,
        crate::OwnedTermRoleSelectionRejection::InvalidPath
    );
    assert_eq!(failure.paths.len(), 1);
    assert!(failure.source.shares_fragment_backing_with(&expected_owner));
    let (OwnedTermStorage::FragmentRoot(recovered), OwnedTermStorage::FragmentRoot(expected_root)) =
        (&failure.source.storage, &expected_owner.storage)
    else {
        panic!("the rejected source remains compound")
    };
    assert!(recovered.same_storage(expected_root));

    drop(failure);
    drop(expected_owner);
    drop(selected_child);
    drop(declared_child);
    assert!(weak.upgrade().is_none());
    assert_eq!(manifest_domain.conservation().retired_manifests, 1);
}

#[test]
fn owned_term_role_selection_advances_the_owner_through_nested_tuple_fields() {
    use crate::OwnedTermRolePath;

    let proof = execution_word_proof();
    let segment_id = SegmentId::new(1).unwrap();
    let outer_offset = WordOffset::new(0).unwrap();
    let inner_offset = WordOffset::new(3).unwrap();
    let words = vec![
        proof.fragment_header(ObjectKind::Tuple, 2).unwrap(),
        proof.fragment_small(11).unwrap(),
        proof.fragment_local(
            super::super::FragmentReferenceKind::Boxed,
            segment_id,
            inner_offset,
        ),
        proof.fragment_header(ObjectKind::Tuple, 2).unwrap(),
        proof.fragment_small(22).unwrap(),
        proof.fragment_small(33).unwrap(),
    ];
    let starts = vec![
        proof.fragment_object_start(outer_offset, FragmentObjectShape::Tuple),
        proof.fragment_object_start(inner_offset, FragmentObjectShape::Tuple),
    ];
    let segment =
        proof.structural_fragment_segment(segment_id, WordCount::new(6).unwrap(), words, starts);
    let root = proof.fragment_root_location(FragmentRootShape::Boxed, segment_id, outer_offset);
    let proof = proof
        .fragment_storage_seal_candidate(vec![segment], vec![root])
        .seal()
        .unwrap()
        .into_parts()
        .0;

    let vm = VmIdentityDomain::new();
    let (_manifest_owner, manifest_domain, _fragment_owner, fragment_domain) = protocol(vm);
    let sealed = fragment_domain
        .begin_local(proof, fragment_domain.empty_local_manifest().unwrap())
        .unwrap()
        .seal()
        .unwrap();
    let mut roots = sealed.into_owned_roots().unwrap().into_terms();
    let source = roots.next().unwrap();
    assert!(roots.next().is_none());

    let selection = source
        .select_same_backing_roles(
            vec![
                OwnedTermRolePath::root(),
                OwnedTermRolePath::root()
                    .tuple_field(1)
                    .unwrap()
                    .tuple_field(1)
                    .unwrap(),
            ]
            .into_boxed_slice(),
        )
        .unwrap();
    let mut roles = selection.into_roles().into_iter();
    let returned_source = roles.next().unwrap();
    let nested_value = roles.next().unwrap();
    assert!(roles.next().is_none());
    let OwnedTermStorage::Inline(value) = &nested_value.storage else {
        panic!("the nested tuple field must retain its portable immediate")
    };
    assert_eq!(value.as_small(), Some(33));

    drop(returned_source);
    drop(nested_value);
    assert_eq!(manifest_domain.conservation().retired_manifests, 1);
}

#[test]
fn owned_term_cohort_rejects_split_owners_and_retires_all_faults() {
    use core::convert::Infallible;

    let vm = VmIdentityDomain::new();
    let (_manifest_owner, manifest_domain, _fragment_owner, fragment_domain) = protocol(vm);
    assert_eq!(
        OwnedTermCohort::new(Vec::new()).unwrap_err(),
        OwnedTermCohortRejection::Empty
    );

    let owned_pair = || {
        let (proof, _, weak) = aliased_multi_root_structural_proof();
        let mut terms = fragment_domain
            .begin_local(proof, fragment_domain.empty_local_manifest().unwrap())
            .unwrap()
            .seal()
            .unwrap()
            .into_owned_roots()
            .unwrap()
            .into_terms();
        let first = terms.next().unwrap();
        let second = terms.next().unwrap();
        assert!(terms.next().is_none());
        (first, second, weak)
    };

    let before = fragment_domain.lifecycle_snapshot();
    let (first, first_alias, first_weak) = owned_pair();
    let (second, second_alias, second_weak) = owned_pair();
    drop(first_alias);
    drop(second_alias);
    assert_eq!(
        OwnedTermCohort::new(vec![first, second]).unwrap_err(),
        OwnedTermCohortRejection::MultipleFragmentBackings
    );
    assert!(first_weak.upgrade().is_none());
    assert!(second_weak.upgrade().is_none());
    assert_eq!(
        fragment_domain.lifecycle_snapshot().retirements,
        before.retirements + 2
    );

    for (point, preparation) in [
        (OwnedTermCohortStorageFault::Retained, false),
        (OwnedTermCohortStorageFault::PreparedRoles, true),
        (OwnedTermCohortStorageFault::PreparedRoots, true),
    ] {
        let (first, second, weak) = owned_pair();
        let before = fragment_domain.lifecycle_snapshot();
        arm_owned_term_cohort_storage_fault(point);
        if preparation {
            let cohort = OwnedTermCohort::new(vec![first, second]).unwrap();
            assert!(matches!(
                cohort.prepare_same_vm_process_cohort_install(
                    |_| -> Result<AtomIndex, Infallible> {
                        unreachable!("compound values do not resolve atoms")
                    }
                ),
                Err(OwnedTermCohortPreparationRejection::Storage)
            ));
        } else {
            assert_eq!(
                OwnedTermCohort::new(vec![first, second]).unwrap_err(),
                OwnedTermCohortRejection::Storage
            );
        }
        assert!(weak.upgrade().is_none());
        assert_eq!(
            fragment_domain.lifecycle_snapshot().retirements,
            before.retirements + 1
        );
    }
    assert!(manifest_domain.conservation().is_fully_released());
}

#[test]
fn owned_term_selected_promotion_publishes_complete_roots_and_retires_on_failure() {
    let vm = VmIdentityDomain::new();
    let (_manifest_owner, manifest_domain, _fragment_owner, fragment_domain) = protocol(vm);

    let (proof, _report, weak) = aliased_multi_root_structural_proof();
    let detached = fragment_domain
        .begin_local(proof, fragment_domain.empty_local_manifest().unwrap())
        .unwrap()
        .seal()
        .unwrap()
        .into_detached_root(1)
        .unwrap();
    let owned = detached.into_owned().unwrap();
    let OwnedTermStorage::FragmentRoot(root) = &owned.storage else {
        panic!("a selected compound root must remain Fragment-owned")
    };
    assert_eq!(root.resolve().unwrap().shape(), FragmentObjectShape::Cons);
    let published = fragment_domain.lifecycle_snapshot();
    assert_eq!(published.shared_root_publications, 1);
    assert_eq!(published.shared_root_capabilities, 2);
    assert_eq!(published.retirements, 0);
    drop(owned);
    assert!(weak.upgrade().is_none());
    assert_eq!(fragment_domain.lifecycle_snapshot().retirements, 1);
    assert_eq!(manifest_domain.conservation().retired_manifests, 1);

    let (proof, _report, weak) = aliased_multi_root_structural_proof();
    let sealed = fragment_domain
        .begin_local(proof, fragment_domain.empty_local_manifest().unwrap())
        .unwrap()
        .seal()
        .unwrap();
    arm_shared_root_publication_fault_after(1);
    assert!(matches!(
        sealed.into_owned_roots(),
        Err(OwnedTermPublicationRejection::Roots(
            SharedRootPublicationRejection::FaultInjected
        ))
    ));
    assert!(weak.upgrade().is_none());
    let rejected = fragment_domain.lifecycle_snapshot();
    assert_eq!(rejected.shared_root_publications, 1);
    assert_eq!(rejected.shared_root_capabilities, 2);
    assert_eq!(rejected.retirements, 2);
    assert_eq!(manifest_domain.conservation().retired_manifests, 2);
}

#[test]
fn fragment_shared_miri_partial_publication_and_final_drop_are_exact() {
    let vm = VmIdentityDomain::new();
    let (_manifest_owner, manifest_domain, _fragment_owner, fragment_domain) = protocol(vm);
    let (proof, _report, weak) = multi_root_structural_proof();
    let manifest = fragment_domain.empty_local_manifest().unwrap();
    let shared = fragment_domain
        .begin_local(proof, manifest)
        .unwrap()
        .seal()
        .unwrap()
        .into_shared()
        .unwrap();
    assert_eq!(shared.strong_count(), 1);

    arm_shared_root_publication_fault_after(1);
    assert_eq!(
        shared.publish_roots().unwrap_err(),
        SharedRootPublicationRejection::FaultInjected
    );
    assert_eq!(shared.strong_count(), 1);
    let after_fault = fragment_domain.lifecycle_snapshot();
    assert_eq!(after_fault.shares, 1);
    assert_eq!(after_fault.shared_root_publications, 0);
    assert_eq!(after_fault.shared_root_capabilities, 0);
    assert_eq!(after_fault.live_registrations, 1);
    assert_eq!(after_fault.retirements, 0);
    assert_eq!(manifest_domain.conservation().retired_manifests, 0);
    assert!(weak.upgrade().is_some());

    let roots = shared.publish_roots().unwrap();
    let mut roots = roots.into_roots();
    assert_eq!(roots.len(), 2);
    let final_root = roots[0].clone();
    assert_eq!(shared.strong_count(), 4);
    drop(shared);
    assert_eq!(final_root.fragment.strong_count(), 3);
    roots.clear();
    assert_eq!(final_root.fragment.strong_count(), 1);
    assert_eq!(fragment_domain.lifecycle_snapshot().live_registrations, 1);
    assert_eq!(fragment_domain.lifecycle_snapshot().retirements, 0);
    assert_eq!(manifest_domain.conservation().retired_manifests, 0);

    // Holding the admission mutex across final release proves that the
    // final backing and manifest Drop chain invokes no callback under, or
    // attempts to reacquire, that internal lock. This exact local manifest
    // is empty, so no carrier release exists on this path.
    let admission = fragment_domain
        .0
        .admission_open
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    drop(final_root);
    drop(admission);

    let final_snapshot = fragment_domain.lifecycle_snapshot();
    assert_eq!(final_snapshot.shares, 1);
    assert_eq!(final_snapshot.shared_root_publications, 1);
    assert_eq!(final_snapshot.shared_root_capabilities, 2);
    assert_eq!(final_snapshot.live_registrations, 0);
    assert_eq!(final_snapshot.retirements, 1);
    assert!(weak.upgrade().is_none());
    let conservation = manifest_domain.conservation();
    assert_eq!(conservation.retired_manifests, 1);
    assert_eq!(conservation.acquired.total(), 0);
    assert_eq!(conservation.released.total(), 0);
    assert!(conservation.is_fully_released());
}

#[test]
fn fragment_shared_miri_accounting_exhaustion_rolls_back_root_batch() {
    for exhaust_publications in [false, true] {
        let vm = VmIdentityDomain::new();
        let (_manifest_owner, manifest_domain, _fragment_owner, fragment_domain) = protocol(vm);
        let (proof, _report, weak) = multi_root_structural_proof();
        let manifest = fragment_domain.empty_local_manifest().unwrap();
        let shared = fragment_domain
            .begin_local(proof, manifest)
            .unwrap()
            .seal()
            .unwrap()
            .into_shared()
            .unwrap();
        let counters = &fragment_domain.0.counters;
        if exhaust_publications {
            counters
                .shared_root_publications
                .store(u64::MAX, Ordering::Relaxed);
        } else {
            counters
                .shared_root_capabilities
                .store(u64::MAX, Ordering::Relaxed);
        }

        assert_eq!(
            shared.publish_roots().unwrap_err(),
            SharedRootPublicationRejection::AccountingOverflow
        );
        assert_eq!(shared.strong_count(), 1);
        assert_eq!(fragment_domain.lifecycle_snapshot().live_registrations, 1);
        assert_eq!(fragment_domain.lifecycle_snapshot().retirements, 0);
        if exhaust_publications {
            assert_eq!(
                fragment_domain
                    .lifecycle_snapshot()
                    .shared_root_capabilities,
                0
            );
            counters
                .shared_root_publications
                .store(0, Ordering::Relaxed);
        } else {
            assert_eq!(
                fragment_domain
                    .lifecycle_snapshot()
                    .shared_root_publications,
                0
            );
            counters
                .shared_root_capabilities
                .store(0, Ordering::Relaxed);
        }

        drop(shared);
        assert!(weak.upgrade().is_none());
        assert_eq!(fragment_domain.lifecycle_snapshot().retirements, 1);
        assert_eq!(manifest_domain.conservation().retired_manifests, 1);
    }
}

#[test]
fn post_join_unwind_retires_storage_manifest_and_registration_exactly_once() {
    let vm = VmIdentityDomain::new();
    let (_manifest_owner, manifest_domain, _fragment_owner, fragment_domain) = protocol(vm);
    assert_eq!(
        fragment_domain.lifecycle_snapshot(),
        FragmentLifecycleSnapshot::default()
    );
    assert_eq!(manifest_domain.conservation(), Default::default());

    let (proof, weak) = {
        let (proof, report, weak) = structural_proof();
        assert_eq!(std::mem::size_of_val(&report), 592);
        (proof, weak)
    };
    let manifest = fragment_domain.empty_local_manifest().unwrap();
    assert!(weak.upgrade().is_some());

    arm_post_join_lifecycle_fault();
    let unwind = catch_unwind(AssertUnwindSafe(|| {
        let _building = fragment_domain
            .begin_local(proof, manifest)
            .expect("valid owner join reaches the armed fault");
    }));
    assert!(unwind.is_err());

    let expected_lifecycle = FragmentLifecycleSnapshot {
        builds: 1,
        retirements: 1,
        ..FragmentLifecycleSnapshot::default()
    };
    assert_eq!(fragment_domain.lifecycle_snapshot(), expected_lifecycle);
    assert!(weak.upgrade().is_none());
    let expected_manifest = crate::external_manifest::ManifestConservation {
        retired_manifests: 1,
        ..Default::default()
    };
    assert_eq!(manifest_domain.conservation(), expected_manifest);
    assert!(manifest_domain.conservation().conserves());
    assert!(manifest_domain.conservation().is_fully_released());

    // No Fragment or manifest owner remains after unwind, so later
    // observations must not record a second terminal action.
    assert_eq!(fragment_domain.lifecycle_snapshot(), expected_lifecycle);
    assert_eq!(manifest_domain.conservation(), expected_manifest);
}

#[test]
fn combined_vm_owner_closes_fragment_before_manifest_and_preserves_retirement() {
    let vm = VmIdentityDomain::new();
    let (mut owner, domain) = FragmentProtocolVmOwner::new(vm).unwrap();
    let manifest_domain = domain.0.manifest.clone();
    let (proof, _, probe) = structural_proof();
    let sealed = domain
        .begin_local(proof, domain.empty_local_manifest().unwrap())
        .unwrap()
        .seal()
        .unwrap();
    assert!(probe.upgrade().is_some());
    drop(manifest_domain.begin_manifest::<()>().unwrap());

    owner.begin_close();
    assert_eq!(
        domain.empty_local_manifest().unwrap_err(),
        FragmentBuildRejection::DomainClosed
    );
    assert_eq!(
        manifest_domain.begin_manifest::<()>().err(),
        Some(ManifestDomainError::Terminal)
    );
    assert_eq!(domain.lifecycle_snapshot().live_registrations, 1);

    drop(sealed);
    assert!(probe.upgrade().is_none());
    let snapshot = domain.lifecycle_snapshot();
    assert_eq!(snapshot.live_registrations, 0);
    assert_eq!(snapshot.retirements, 1);
}

#[test]
fn protocol_handles_and_telemetry_are_fixed_without_a_live_registry() {
    assert_eq!(
        std::mem::size_of::<FragmentVmDomain>(),
        std::mem::size_of::<usize>()
    );
    assert_eq!(
        std::mem::size_of::<FragmentOwnerGeneration>(),
        std::mem::size_of::<u64>()
    );
    assert_eq!(
        std::mem::size_of::<SharedImmutableFragment>(),
        std::mem::size_of::<usize>()
    );
    assert_eq!(std::mem::size_of::<SharedFragmentRoot>(), 32);
    assert_eq!(std::mem::size_of::<SharedFragmentRootGroup>(), 24);
    // Payload carrier metadata retains allocation handles and the immutable
    // producer backing size. Manifest and backing laws observe its requested
    // bytes separately from semantic policy credit.
    assert_eq!(std::mem::size_of::<FragmentMagicOwner>(), 72);
    assert_eq!(std::mem::align_of::<FragmentMagicOwner>(), 8);
    // The registration retains five scalar charges so final retirement can
    // debit the original domain without consulting a live registry.
    assert_eq!(
        std::mem::size_of::<FragmentRegistration>(),
        std::mem::size_of::<FragmentVmDomain>() + 5 * std::mem::size_of::<u64>()
    );
    assert_eq!(
        std::mem::size_of::<FragmentDomainCounters>(),
        (20 + 6) * std::mem::size_of::<AtomicU64>(),
        "test builds retain event and heap-copy subtype evidence"
    );
}

#[test]
fn exact_manifest_domain_and_vm_binding_reject_before_registration() {
    let vm = VmIdentityDomain::new();
    let (_first_owner, first_manifest) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
    let (_second_owner, second_manifest) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
    let (_fragment_owner, fragment_domain) =
        FragmentVmOwner::new(vm.clone(), first_manifest).unwrap();
    let foreign_empty = LocalFragmentManifest {
        inner: second_manifest
            .begin_manifest::<FragmentLeaseCarrier>()
            .unwrap()
            .seal(),
    };
    let (proof, _report, weak) = structural_proof();
    assert_eq!(
        fragment_domain
            .begin_local(proof, foreign_empty)
            .unwrap_err(),
        FragmentBuildRejection::ManifestDomainMismatch
    );
    assert!(weak.upgrade().is_none());
    assert_eq!(fragment_domain.lifecycle_snapshot().live_registrations, 0);
    assert_eq!(second_manifest.conservation().retired_manifests, 1);

    let other_vm = VmIdentityDomain::new();
    assert_eq!(
        FragmentVmOwner::new(other_vm, second_manifest).unwrap_err(),
        FragmentBuildRejection::ManifestVmMismatch
    );
}

#[test]
fn vm_wide_generations_do_not_collide_across_fragment_protocol_domains() {
    let vm = VmIdentityDomain::new();
    let (_manifest_owner_a, manifest_a) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
    let (_manifest_owner_b, manifest_b) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
    let (_fragment_owner_a, domain_a) = FragmentVmOwner::new(vm.clone(), manifest_a).unwrap();
    let (_fragment_owner_b, domain_b) = FragmentVmOwner::new(vm, manifest_b).unwrap();
    let (sealed_a, _) = sealed(&domain_a);
    let (sealed_b, _) = sealed(&domain_b);
    assert_ne!(
        sealed_a.identity().fragment_generation(),
        sealed_b.identity().fragment_generation()
    );
    sealed_a.retire();
    sealed_b.retire();
    assert_eq!(domain_a.lifecycle_snapshot().retirements, 1);
    assert_eq!(domain_b.lifecycle_snapshot().retirements, 1);
}

#[test]
fn concurrent_builders_mint_distinct_generations_without_a_registry() {
    let vm = VmIdentityDomain::new();
    let (_manifest_owner, _, _fragment_owner, fragment_domain) = protocol(vm);
    let handles = (0..8)
        .map(|_| {
            let domain = fragment_domain.clone();
            std::thread::spawn(move || {
                let (proof, _report, weak) = structural_proof();
                let manifest = domain.empty_local_manifest().unwrap();
                let sealed = domain.begin_local(proof, manifest).unwrap().seal().unwrap();
                (sealed, weak)
            })
        })
        .collect::<Vec<_>>();
    let sealed = handles
        .into_iter()
        .map(|handle| handle.join().unwrap())
        .collect::<Vec<_>>();
    let generations = sealed
        .iter()
        .map(|(sealed, _)| sealed.identity().fragment_generation())
        .collect::<HashSet<_>>();
    assert_eq!(generations.len(), sealed.len());
    assert_eq!(
        fragment_domain.lifecycle_snapshot().live_registrations,
        u64::try_from(sealed.len()).unwrap()
    );
    for (sealed, weak) in sealed {
        sealed.retire();
        assert!(weak.upgrade().is_none());
    }
    let snapshot = fragment_domain.lifecycle_snapshot();
    assert_eq!(snapshot.live_registrations, 0);
    assert_eq!(snapshot.retirements, 8);
}

#[test]
fn closed_or_terminal_domains_consume_inputs_without_registration_leaks() {
    let vm = VmIdentityDomain::new();
    let (manifest_owner, manifest_domain, fragment_owner, fragment_domain) = protocol(vm.clone());
    let manifest = fragment_domain.empty_local_manifest().unwrap();
    fragment_owner.close();
    let (proof, _report, weak) = structural_proof();
    assert_eq!(
        fragment_domain.begin_local(proof, manifest).unwrap_err(),
        FragmentBuildRejection::DomainClosed
    );
    assert!(weak.upgrade().is_none());
    assert_eq!(fragment_domain.lifecycle_snapshot().live_registrations, 0);
    assert_eq!(manifest_domain.conservation().retired_manifests, 1);
    drop(manifest_owner);

    let vm = VmIdentityDomain::new();
    let runtime_owner = VmIdentityRuntimeOwner::new(vm.clone());
    let (_manifest_owner, manifest_domain, _fragment_owner, fragment_domain) = protocol(vm);
    let manifest = fragment_domain.empty_local_manifest().unwrap();
    drop(runtime_owner);
    let (proof, _report, weak) = structural_proof();
    assert_eq!(
        fragment_domain.begin_local(proof, manifest).unwrap_err(),
        FragmentBuildRejection::VmTerminal
    );
    assert!(weak.upgrade().is_none());
    assert_eq!(fragment_domain.lifecycle_snapshot().live_registrations, 0);
    assert_eq!(manifest_domain.conservation().retired_manifests, 1);
}

#[test]
fn terminal_vm_consumes_unique_share_without_publishing_shared_authority() {
    let vm = VmIdentityDomain::new();
    let runtime_owner = VmIdentityRuntimeOwner::new(vm.clone());
    let (_manifest_owner, manifest_domain, _fragment_owner, fragment_domain) = protocol(vm);
    let (sealed, weak) = sealed(&fragment_domain);
    drop(runtime_owner);

    assert_eq!(
        sealed.into_shared().unwrap_err(),
        FragmentShareRejection::VmTerminal
    );
    let snapshot = fragment_domain.lifecycle_snapshot();
    assert_eq!(snapshot.shares, 0);
    assert_eq!(snapshot.share_vm_terminal_rejections, 1);
    assert_eq!(snapshot.live_registrations, 0);
    assert_eq!(snapshot.retirements, 1);
    assert!(weak.upgrade().is_none());
    assert_eq!(manifest_domain.conservation().retired_manifests, 1);
}

#[test]
fn vm_terminalization_rejects_local_manifests_and_seals() {
    let vm = VmIdentityDomain::new();
    let runtime_owner = VmIdentityRuntimeOwner::new(vm.clone());
    let (_manifest_owner, manifest_domain, _fragment_owner, fragment_domain) = protocol(vm);
    let (proof, _report, weak) = structural_proof();
    let manifest = fragment_domain.empty_local_manifest().unwrap();
    let building = fragment_domain.begin_local(proof, manifest).unwrap();
    drop(runtime_owner);
    assert_eq!(
        fragment_domain.empty_local_manifest().unwrap_err(),
        FragmentBuildRejection::VmTerminal
    );
    assert_eq!(
        building.seal().unwrap_err(),
        FragmentBuildRejection::VmTerminal
    );
    assert!(weak.upgrade().is_none());
    let snapshot = fragment_domain.lifecycle_snapshot();
    assert_eq!(snapshot.builds, 1);
    assert_eq!(snapshot.seals, 0);
    assert_eq!(snapshot.seal_vm_terminal_rejections, 1);
    assert_eq!(snapshot.retirements, 1);
    assert_eq!(snapshot.live_registrations, 0);
    assert_eq!(manifest_domain.conservation().retired_manifests, 1);
}

#[test]
fn ordinary_drop_retires_each_unique_state_without_duplicate_cleanup() {
    let vm = VmIdentityDomain::new();
    let (_manifest_owner, manifest_domain, _fragment_owner, fragment_domain) = protocol(vm.clone());
    let (proof, _report, building_probe) = structural_proof();
    let manifest = fragment_domain.empty_local_manifest().unwrap();
    let building = fragment_domain.begin_local(proof, manifest).unwrap();
    drop(building);
    assert!(building_probe.upgrade().is_none());

    let (sealed, sealed_probe) = sealed(&fragment_domain);
    drop(sealed);
    assert!(sealed_probe.upgrade().is_none());

    let snapshot = fragment_domain.lifecycle_snapshot();
    assert_eq!(snapshot.builds, 2);
    assert_eq!(snapshot.retirements, 2);
    assert_eq!(snapshot.live_registrations, 0);
    assert_eq!(snapshot.live_backing_requested_bytes, 0);
    assert_eq!(snapshot.live_backing_requested_allocations, 0);
    assert_eq!(manifest_domain.conservation().retired_manifests, 2);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    #[test]
    fn shared_root_clone_and_drop_order_has_one_final_terminal(
        operations in proptest::collection::vec(any::<u8>(), 0..48),
    ) {
        let vm = VmIdentityDomain::new();
        let (_manifest_owner, manifest_domain, _fragment_owner, fragment_domain) =
            protocol(vm);
        let (proof, _report, weak) = multi_root_structural_proof();
        let manifest = fragment_domain.empty_local_manifest().unwrap();
        let shared = fragment_domain
            .begin_local(proof, manifest)
            .unwrap()
            .seal()
            .unwrap()
            .into_shared()
            .unwrap();
        let roots = shared.publish_roots().unwrap();
        let mut capabilities = roots.into_roots();
        for root in &capabilities {
            prop_assert!(root.resolve().is_ok());
        }
        drop(shared);

        for operation in operations {
            if capabilities.is_empty() {
                prop_assert_eq!(fragment_domain.lifecycle_snapshot().retirements, 1);
                prop_assert_eq!(manifest_domain.conservation().retired_manifests, 1);
                continue;
            }
            let index = usize::from(operation) % capabilities.len();
            if operation & 1 == 0 {
                capabilities.push(capabilities[index].clone());
            } else {
                drop(capabilities.swap_remove(index));
            }
            let snapshot = fragment_domain.lifecycle_snapshot();
            if capabilities.is_empty() {
                prop_assert_eq!(snapshot.live_registrations, 0);
                prop_assert_eq!(snapshot.retirements, 1);
                prop_assert_eq!(manifest_domain.conservation().retired_manifests, 1);
                prop_assert!(weak.upgrade().is_none());
            } else {
                prop_assert_eq!(snapshot.live_registrations, 1);
                prop_assert_eq!(snapshot.retirements, 0);
                prop_assert_eq!(manifest_domain.conservation().retired_manifests, 0);
                prop_assert!(weak.upgrade().is_some());
            }
        }

        capabilities.clear();
        let snapshot = fragment_domain.lifecycle_snapshot();
        prop_assert_eq!(snapshot.live_registrations, 0);
        prop_assert_eq!(snapshot.retirements, 1);
        prop_assert_eq!(manifest_domain.conservation().retired_manifests, 1);
        prop_assert!(weak.upgrade().is_none());
    }
}

#[test]
fn module_literal_external_identity_admission_refuses_then_retains_the_vm_entry() {
    let vm = VmIdentityDomain::new();
    let (_manifest_owner, _manifest_domain, _fragment_owner, domain) = protocol(vm.clone());
    let node = erly_symbols::Atom::known("literal-qualified@identity.test");
    let pid = Pid::external(erly_symbols::Pid::new(node.clone(), 11, 13, 43));
    let port = Port::external(erly_symbols::Port::new(node.clone(), 17, 43));
    let reference = Ref::external(erly_symbols::Ref::new(node.clone(), 43, &[19, 23, 29]).unwrap());
    let entries = || {
        Box::new([
            ModuleLiteralManifestEntry::external_pid(
                pid.clone(),
                SegmentId::new(1).unwrap(),
                WordOffset::new(1).unwrap(),
            ),
            ModuleLiteralManifestEntry::external_port(
                port.clone(),
                SegmentId::new(1).unwrap(),
                WordOffset::new(2).unwrap(),
            ),
            ModuleLiteralManifestEntry::external_ref(
                reference.clone(),
                SegmentId::new(1).unwrap(),
                WordOffset::new(3).unwrap(),
            ),
        ])
    };
    vm.fail_next_node_identity_admission();
    assert!(matches!(
        domain.module_literal_manifest(entries()),
        Err(FragmentBuildRejection::ManifestStorage)
    ));
    assert_eq!(vm.retained_node_identity_count(&node), 0);
    let manifest = domain.module_literal_manifest(entries()).unwrap();
    assert_eq!(vm.retained_node_identity_count(&node), 3);
    drop(manifest);
    assert_eq!(vm.retained_node_identity_count(&node), 0);
}

#[test]
fn persistent_literal_area_counts_original_binary_carriers_across_roles() {
    for shared_carrier in [true, false] {
        let vm = VmIdentityDomain::new();
        let (_manifest_owner, _manifest_domain, _fragment_owner, domain) = protocol(vm.clone());
        let source = domain
            .begin_binary_source(BinaryStorage::ordinary(Arc::from(vec![0x5a; 65])))
            .unwrap_or_else(|_| panic!("the original binary payload is admitted"));
        let mut manifest = domain.begin_manifest().unwrap();
        if !shared_carrier {
            manifest
                .acquire(
                    &source,
                    SegmentId::new(1).unwrap(),
                    WordOffset::new(4).unwrap(),
                )
                .unwrap();
        }
        manifest
            .acquire(
                &source,
                SegmentId::new(1).unwrap(),
                WordOffset::new(9).unwrap(),
            )
            .unwrap();
        drop(source);
        let proof = if shared_carrier {
            binary_alias_window_structural_proof(
                ObjectKind::BitBinary,
                513,
                7,
                ObjectKind::Binary,
                520,
                0,
            )
        } else {
            leased_binary_pair_structural_proof(1, 2, false)
        };
        let group = domain
            .begin_local(proof, manifest.seal())
            .unwrap()
            .seal()
            .unwrap()
            .into_owned_roots()
            .unwrap();
        let cohort = OwnedTermCohort::new(group.into_terms().collect()).unwrap();
        let version = crate::ResidentPersistentTermStoreVersion::new(domain.clone())
            .put_cohort(cohort)
            .unwrap_or_else(|_| panic!("the exact pair retains one original Fragment"))
            .into_version()
            .unwrap();
        let key = version.snapshot().unwrap().pop().unwrap().0;
        let (_, release) = version.erase(key).unwrap().into_parts();
        let release = release.unwrap();
        assert!(release.requires_literal_collection());
        // Both cases retain the same underlying payload. Only the exact
        // original BinRef carrier identity changes their shared-copy area.
        assert_eq!(
            release.original_area_words(),
            Ok(Some(if shared_carrier { 16 } else { 19 }))
        );
    }
}

#[test]
fn persistent_empty_tuple_binding_keeps_global_value_without_literal_release() {
    let vm = VmIdentityDomain::new();
    let (_manifest_owner, _manifest_domain, _fragment_owner, domain) = protocol(vm.clone());
    for legacy_fragment in [false, true] {
        let mut donor = None;
        let value = if legacy_fragment {
            let (proof, _, probe) = structural_proof();
            donor = Some(probe);
            domain
                .begin_local(proof, domain.empty_local_manifest().unwrap())
                .unwrap()
                .seal()
                .unwrap()
                .into_owned_roots()
                .unwrap()
                .into_terms()
                .next()
                .unwrap()
        } else {
            OwnedTerm::portable_empty_tuple()
        };
        let mut put = crate::ResidentPersistentTermStoreVersion::new(domain.clone())
            .put(OwnedTerm::portable_small(1).unwrap(), value)
            .unwrap();
        let unused = put.take_unused_inputs().collect::<Vec<_>>();
        let version = put.into_version().unwrap();
        if let Some(probe) = &donor {
            assert!(
                probe.upgrade().is_some(),
                "the unused input still owns its backing"
            );
        }
        drop(unused);
        if let Some(probe) = &donor {
            assert!(
                probe.upgrade().is_none(),
                "the global value retains no donor backing"
            );
        }
        let old = version
            .lookup(OwnedTerm::portable_small(1).unwrap())
            .unwrap()
            .unwrap();
        assert!(matches!(&old.storage, OwnedTermStorage::Inline(value) if value.is_empty_tuple()));
        assert_eq!(old.persistent_value_is_published(), None);
        let erased = version
            .erase(OwnedTerm::portable_small(1).unwrap())
            .unwrap();
        assert!(erased.removed());
        let (next, release) = erased.into_parts();
        // OTP 29 copy.c excludes the global empty tuple from literal copying,
        // even when copy_literals is set. It remains a boxed BEAM tuple, but
        // no process borrows this entry's area through the global value.
        assert!(release.is_none());
        assert!(
            next.lookup(OwnedTerm::portable_small(1).unwrap())
                .unwrap()
                .is_none()
        );
        drop((version, next));
        assert!(matches!(&old.storage, OwnedTermStorage::Inline(value) if value.is_empty_tuple()));
        assert_eq!(old.persistent_value_is_published(), None);
    }
}

#[test]
fn bounded_detach_manifest_and_local_join_keep_work_charges_and_close() {
    fn assert_send<T: Send>() {}
    assert_send::<FragmentDetachManifestPreparation>();
    assert_send::<FragmentLocalPreparationSession>();
    const COUNT: usize = 31;
    let vm = VmIdentityDomain::new();
    let (_manifest_owner, _manifest_domain, _fragment_owner, domain) = protocol(vm.clone());
    let resource = test_resource();
    let segment = SegmentId::new(1).unwrap();
    let make_proof = || {
        let proof = execution_word_proof();
        let mut words = Vec::new();
        let mut starts = Vec::new();
        let mut roots = Vec::new();
        for index in 0..COUNT {
            let offset = WordOffset::new((index * 2) as u64).unwrap();
            starts.push(proof.fragment_object_start(offset, FragmentObjectShape::Resource));
            roots.push(proof.fragment_root_location(FragmentRootShape::Boxed, segment, offset));
            words.push(proof.fragment_header(ObjectKind::Resource, 1).unwrap());
            words.push(
                proof
                    .fragment_lease_id(NonZeroU32::new(index as u32 + 1).unwrap())
                    .unwrap(),
            );
        }
        proof
            .fragment_storage_seal_candidate(
                vec![proof.structural_fragment_segment(
                    segment,
                    WordCount::new(words.len() as u64).unwrap(),
                    words,
                    starts,
                )],
                roots,
            )
            .seal()
            .unwrap()
            .into_parts()
            .0
    };
    let make_entries = || {
        (0..COUNT)
            .map(|index| {
                RegionSetDetachBinaryManifestEntry::resource(
                    resource.clone(),
                    segment,
                    WordOffset::new((index * 2 + 1) as u64).unwrap(),
                )
                .unwrap_or_else(|_| panic!("the fixture retains one Resource owner"))
            })
            .collect::<Vec<_>>()
            .into_boxed_slice()
    };
    let mut work_totals = Vec::new();
    for budget in [1, 7] {
        let mut manifest = domain.start_region_set_detach_manifest(make_entries());
        let zero = manifest.advance(0);
        assert_eq!(zero.work_performed, 0);
        assert!(matches!(
            zero.result,
            Ok(FragmentDetachManifestProgress::Pending)
        ));
        let mut work = 0;
        let manifest = loop {
            let before = manifest.builder.as_ref().map_or(0, |builder| builder.len());
            let step = manifest.advance(budget);
            assert!(step.work_performed > 0 && step.work_performed <= budget);
            work += step.work_performed;
            match step.result.unwrap() {
                FragmentDetachManifestProgress::Pending => {
                    let after = manifest.builder.as_ref().map_or(0, |builder| builder.len());
                    assert!(after.saturating_sub(before) <= budget);
                }
                FragmentDetachManifestProgress::Ready(manifest) => break manifest,
            }
        };
        let expected = manifest.retained_storage_report().unwrap();
        let mut local = domain.start_local(make_proof(), manifest);
        let zero = local.advance(0);
        assert_eq!(zero.work_performed, 0);
        assert!(matches!(zero.result, Ok(None)));
        let building = loop {
            let before = local
                .validation
                .as_ref()
                .map_or(0, |validation| validation.seen.len());
            let step = local.advance(budget);
            assert!(step.work_performed > 0 && step.work_performed <= budget);
            work += step.work_performed;
            match step.result.unwrap() {
                None => {
                    let after = local
                        .validation
                        .as_ref()
                        .map_or(0, |validation| validation.seen.len());
                    assert!(after.saturating_sub(before) <= budget);
                    assert_eq!(domain.lifecycle_snapshot().live_registrations, 0);
                }
                Some(building) => break building,
            }
        };
        let fragment = building.seal().unwrap();
        assert_eq!(
            fragment.region_set_detach_retained_manifest_accounting(),
            (expected.0, expected.1, 0)
        );
        assert_eq!(domain.lifecycle_snapshot().live_registrations, 1);
        let mut roots = fragment.prepare_owned_roots().unwrap();
        while !roots.advance_one().unwrap() {}
        let roots = roots.finish().unwrap();
        assert_eq!(roots.len(), COUNT);
        drop(roots);
        assert_eq!(domain.lifecycle_snapshot().live_registrations, 0);
        assert_eq!(domain.lifecycle_snapshot().live_manifest_requested_bytes, 0);
        assert_eq!(resource.strong_count(), 1);
        work_totals.push(work);
    }
    assert_eq!(work_totals[0], work_totals[1]);

    let vm = VmIdentityDomain::new();
    let (_manifest_owner, _manifest_domain, fragment_owner, domain) = protocol(vm);
    let mut pending = domain.start_region_set_detach_manifest(make_entries());
    assert!(matches!(
        pending.advance(1).result,
        Ok(FragmentDetachManifestProgress::Pending)
    ));
    assert!(matches!(
        pending.advance(1).result,
        Ok(FragmentDetachManifestProgress::Pending)
    ));
    fragment_owner.close();
    let failed = pending.advance(1);
    assert_eq!(failed.work_performed, 1);
    assert!(matches!(
        failed.result,
        Err(FragmentBuildRejection::DomainClosed)
    ));
    assert!(
        resource.strong_count() > 1,
        "failed preparation retains partial owners for cancellation"
    );
    drop(pending);
    assert_eq!(resource.strong_count(), 1);

    let vm = VmIdentityDomain::new();
    let (_manifest_owner, _manifest_domain, fragment_owner, domain) = protocol(vm);
    let manifest = domain.region_set_detach_manifest(make_entries()).unwrap();
    let mut pending = domain.start_local(make_proof(), manifest);
    while !matches!(pending.phase, FragmentLocalPreparationPhase::Admit) {
        let step = pending.advance(1);
        assert_eq!(step.work_performed, 1);
        assert!(matches!(step.result, Ok(None)));
    }
    fragment_owner.close();
    let failed = pending.advance(1);
    assert_eq!(failed.work_performed, 1);
    assert!(matches!(
        failed.result,
        Err(FragmentBuildRejection::DomainClosed)
    ));
    assert_eq!(domain.lifecycle_snapshot().live_registrations, 0);
    assert!(resource.strong_count() > 1);
    drop(pending);
    assert_eq!(resource.strong_count(), 1);
}

#[test]
fn bounded_origin_install_retains_unique_custody_and_rejects_unordered_origins() {
    fn assert_send<T: Send>() {}
    assert_send::<FragmentDetachedOriginsPreparationStorage>();
    const COUNT: usize = 17;
    let vm = VmIdentityDomain::new();
    let (_manifest_owner, _manifest_domain, _fragment_owner, domain) = protocol(vm.clone());
    let make = |count: usize| {
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let mut words = Vec::new();
        let mut starts = Vec::new();
        let mut roots = Vec::new();
        for index in 0..count {
            let offset = WordOffset::new((index * 2) as u64).unwrap();
            starts.push(proof.fragment_object_start(offset, FragmentObjectShape::Tuple));
            roots.push(proof.fragment_root_location(FragmentRootShape::Boxed, segment, offset));
            words.extend([
                proof.fragment_header(ObjectKind::Tuple, 1).unwrap(),
                proof.fragment_nil(),
            ]);
        }
        let proof = proof
            .fragment_storage_seal_candidate(
                vec![proof.structural_fragment_segment(
                    segment,
                    WordCount::new(words.len() as u64).unwrap(),
                    words,
                    starts,
                )],
                roots,
            )
            .seal()
            .unwrap()
            .into_parts()
            .0;
        domain
            .begin_local(proof, domain.empty_local_manifest().unwrap())
            .unwrap()
            .seal()
            .unwrap()
    };
    let donor = make(1)
        .stamp_activated_module_literal_origin(ModuleLiteralSourceQualification::new(), vm)
        .unwrap();
    let origin = donor
        .backing
        .activated_module_literal_origin
        .as_ref()
        .unwrap()
        .clone();
    let source_root = donor
        .backing
        .resolve_root(&donor.backing.root_id(0).unwrap())
        .unwrap();
    let target = make(COUNT);
    let locations = (0..COUNT)
        .map(|index| {
            target
                .backing
                .root_group
                .roots
                .location(NonZeroU32::new(index as u32 + 1).unwrap())
                .unwrap()
        })
        .collect::<Vec<_>>();
    let entries = locations
        .iter()
        .copied()
        .map(|detached_root| DetachedModuleLiteralOrigin {
            detached_root,
            origin: origin.clone(),
            source_root,
        })
        .collect::<Vec<_>>()
        .into_boxed_slice();
    let before = domain.lifecycle_snapshot();
    let mut install = target.start_detached_module_literal_origins(entries);
    let zero = install.advance(0);
    assert_eq!(zero.work_performed, 0);
    assert!(matches!(
        zero.result,
        Ok(FragmentDetachedOriginsPreparationProgress::Pending)
    ));
    loop {
        let previous = install.storage.validation.next;
        let step = install.advance(1);
        assert_eq!(step.work_performed, 1);
        match step.result.unwrap() {
            FragmentDetachedOriginsPreparationProgress::Pending => {
                assert!(install.storage.validation.next - previous <= 1);
                install =
                    FragmentDetachedOriginsPreparationSession::from_storage(install.into_storage());
            }
            FragmentDetachedOriginsPreparationProgress::Ready => break,
        }
    }
    let target = install.take_ready();
    assert_eq!(target.backing.detached_module_literal_origins.len(), COUNT);
    assert_eq!(
        domain
            .lifecycle_snapshot()
            .live_backing_requested_allocations,
        before.live_backing_requested_allocations + 1
    );
    assert_eq!(
        domain.lifecycle_snapshot().live_backing_requested_bytes,
        before.live_backing_requested_bytes
            + (COUNT * core::mem::size_of::<DetachedModuleLiteralOrigin>()) as u64
    );
    drop(target);

    for order in [[0, 0], [1, 0]] {
        let target = make(COUNT);
        let entries = order.map(|index| DetachedModuleLiteralOrigin {
            detached_root: locations[index],
            origin: origin.clone(),
            source_root,
        });
        let before = domain.lifecycle_snapshot();
        let mut install = target.start_detached_module_literal_origins(Box::new(entries));
        loop {
            let step = install.advance(1);
            assert_eq!(step.work_performed, 1);
            match step.result {
                Ok(FragmentDetachedOriginsPreparationProgress::Pending) => {}
                Ok(FragmentDetachedOriginsPreparationProgress::Ready) => {
                    panic!("non-strict origin order must reject")
                }
                Err(error) => {
                    assert_eq!(error, FragmentBuildRejection::ManifestMetadata);
                    assert_eq!(
                        domain.lifecycle_snapshot().live_backing_requested_bytes,
                        before.live_backing_requested_bytes
                    );
                    break;
                }
            }
        }
        drop(install);
    }

    let no_origin = make(1)
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let no_origin_root = no_origin.storage.fragment_root().unwrap();
    let no_origin_resolved = no_origin_root.resolve().unwrap();
    assert_eq!(
        no_origin_root.literal_copy_root_step(no_origin_resolved, 0),
        Some(false)
    );
    assert!(!no_origin_root.is_literal_copy_root(no_origin_resolved));

    let unmatched_target = make(COUNT);
    let unmatched_locations = (0..COUNT)
        .map(|index| {
            unmatched_target
                .backing
                .root_group
                .roots
                .location(NonZeroU32::new(index as u32 + 1).unwrap())
                .unwrap()
        })
        .collect::<Vec<_>>();
    let entry = DetachedModuleLiteralOrigin {
        detached_root: unmatched_locations[1],
        origin: origin.clone(),
        source_root,
    };
    let mut install =
        unmatched_target.start_detached_module_literal_origins(vec![entry].into_boxed_slice());
    loop {
        let step = install.advance(1);
        assert_eq!(step.work_performed, 1);
        match step.result.unwrap() {
            FragmentDetachedOriginsPreparationProgress::Pending => {}
            FragmentDetachedOriginsPreparationProgress::Ready => break,
        }
    }
    let unmatched = install
        .take_ready()
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let unmatched_root = unmatched.storage.fragment_root().unwrap();
    let unmatched_resolved = unmatched_root.resolve().unwrap();
    assert_eq!(
        unmatched_root.literal_copy_root_step(unmatched_resolved, 0),
        None,
        "an extant nonmatching origin asks the cursor to advance"
    );
    assert_eq!(
        unmatched_root.literal_copy_root_step(unmatched_resolved, 1),
        Some(false),
        "origin exhaustion terminates as a nonliteral result"
    );
    assert!(!unmatched_root.is_literal_copy_root(unmatched_resolved));

    drop((no_origin, unmatched));
    drop(donor);
    assert_eq!(domain.lifecycle_snapshot().live_registrations, 0);
    assert_eq!(
        domain
            .lifecycle_snapshot()
            .live_backing_requested_allocations,
        0
    );
}

#[test]
fn cancelled_unacquired_detach_entries_use_contained_retirement() {
    let vm = VmIdentityDomain::new();
    let (_manifest_owner, _manifest_domain, _fragment_owner, domain) = protocol(vm);
    let drops = Arc::new(AtomicU64::new(0));
    let close_calls = Arc::new(AtomicU64::new(0));
    let payload_drops = Arc::new(AtomicU64::new(0));
    let entries = (0..2)
        .map(|index| {
            RegionSetDetachBinaryManifestEntry::resource(
                hostile_resource(
                    Arc::clone(&drops),
                    Arc::clone(&close_calls),
                    Arc::clone(&payload_drops),
                ),
                SegmentId::new(1).unwrap(),
                WordOffset::new(index * 2 + 1).unwrap(),
            )
            .unwrap_or_else(|_| panic!("the fixture retains one hostile Resource owner"))
        })
        .collect::<Vec<_>>()
        .into_boxed_slice();
    let pending = domain.start_region_set_detach_manifest(entries);
    assert!(catch_unwind(AssertUnwindSafe(|| drop(pending))).is_ok());
    assert_eq!(drops.load(Ordering::Relaxed), 2);
    assert_eq!(payload_drops.load(Ordering::Relaxed), 0);
}

#[test]
fn owned_root_reservation_refusal_returns_the_original_unique_owner() {
    let vm = VmIdentityDomain::new();
    let (_manifest_owner, _manifest_domain, _fragment_owner, domain) = protocol(vm);
    let resource = test_resource();
    let entries = vec![
        RegionSetDetachBinaryManifestEntry::resource(
            resource.clone(),
            SegmentId::new(1).unwrap(),
            WordOffset::new(1).unwrap(),
        )
        .unwrap_or_else(|_| panic!("the fixture retains one Resource owner")),
    ]
    .into_boxed_slice();
    let manifest = domain.region_set_detach_manifest(entries).unwrap();
    let unique = domain
        .begin_local(resource_structural_proof(1), manifest)
        .unwrap()
        .seal()
        .unwrap();
    let identity = unique.identity();
    let before = domain.lifecycle_snapshot();
    OWNED_ROOT_PREPARATION_ALLOCATION_FAULT.with(|armed| assert!(!armed.replace(true)));
    let (unique, rejection) = match unique.prepare_owned_roots_recoverable() {
        Ok(_) => panic!("the root-vector admission must refuse"),
        Err(failure) => failure,
    };
    assert!(matches!(
        rejection,
        OwnedTermPublicationRejection::Roots(SharedRootPublicationRejection::Storage)
    ));
    assert_eq!(unique.identity(), identity);
    assert_eq!(domain.lifecycle_snapshot().shares, before.shares);
    assert_eq!(
        domain.lifecycle_snapshot().live_registrations,
        before.live_registrations
    );
    assert_eq!(resource.strong_count(), 2);
    let mut preparation = unique
        .prepare_owned_roots_recoverable()
        .unwrap_or_else(|_| panic!("the unchanged owner can retry"));
    assert!(preparation.advance_one().unwrap());
    drop(preparation.finish().unwrap());
    assert_eq!(resource.strong_count(), 1);
    assert_eq!(domain.lifecycle_snapshot().live_registrations, 0);
}

#[test]
fn recoverable_root_publication_preserves_owner_across_vm_share_refusal() {
    for after_reservation in [false, true] {
        let vm = VmIdentityDomain::new();
        let runtime = VmIdentityRuntimeOwner::new(vm.clone());
        let (_manifest_owner, _manifest_domain, _fragment_owner, domain) = protocol(vm);
        let (unique, weak) = sealed(&domain);
        let identity = unique.identity();
        if after_reservation {
            OWNED_ROOT_PREPARATION_TERMINALIZE_AFTER_RESERVE.with(|owner| {
                assert!(owner.borrow_mut().replace(runtime).is_none());
            });
        } else {
            drop(runtime);
        }
        let (unique, rejection) = match unique.prepare_owned_roots_recoverable() {
            Ok(_) => panic!("terminal VM sharing must refuse"),
            Err(failure) => failure,
        };
        assert!(matches!(
            rejection,
            OwnedTermPublicationRejection::Share(FragmentShareRejection::VmTerminal)
        ));
        assert_eq!(unique.identity(), identity);
        assert!(weak.upgrade().is_some());
        let snapshot = domain.lifecycle_snapshot();
        assert_eq!(snapshot.shares, 0);
        assert_eq!(snapshot.share_vm_terminal_rejections, 1);
        assert_eq!(snapshot.live_registrations, 1);
        drop(unique);
        assert!(weak.upgrade().is_none());
        assert_eq!(domain.lifecycle_snapshot().live_registrations, 0);
    }

    let vm = VmIdentityDomain::new();
    let (_manifest_owner, _manifest_domain, _fragment_owner, domain) = protocol(vm);
    let (unique, weak) = sealed(&domain);
    let owned = unique.into_owned_roots().unwrap();
    assert_eq!(owned.len(), 1);
    drop(owned);
    assert!(weak.upgrade().is_none());
    let (unique, weak) = sealed(&domain);
    OWNED_ROOT_PREPARATION_ALLOCATION_FAULT.with(|armed| assert!(!armed.replace(true)));
    match unique.prepare_owned_roots() {
        Ok(_) => panic!("the synchronous reservation must refuse"),
        Err(error) => assert!(matches!(
            error,
            OwnedTermPublicationRejection::Roots(SharedRootPublicationRejection::Storage)
        )),
    }
    assert!(
        weak.upgrade().is_none(),
        "the public consuming wrapper retires refused output"
    );
}
