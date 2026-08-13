//! Exhaustive family classification for the temporary owning-term bridge.
//!
//! This module changes no constructor or production `Term` operation. It gives
//! the safe migration build one deletion ledger for the legacy representation
//! and one complete interior-slot visitor for containers that can eventually
//! hold non-owning process words.

use crate::external_manifest::ExternalLeaseKind;
use crate::{ReprViewMut, Term};

#[cfg(test)]
const OWNER_DESCRIPTOR_FAMILY_DESIGN_ANCHOR: &str = "owner-descriptor-families-v1: 80:cons,81:big-int,82:float,83:ref,84:magic-ref,85:fun,86:port,87:resource,88:pid,89:tuple,8a:flat-map,8b:hamt-map,8c:binary,8d:bit-binary,8e:match-context,8f:native-record";

/// Representation family seen by the temporary term-kernel migration.
///
/// Every heap-backed variant names one exact current tag family. Removing the
/// private legacy marker implementation for a migrated family makes the
/// classifier fail to compile until that legacy arm is deleted. `Immediate`
/// is deliberately separate because its word never owns storage.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MigrationTermFamily {
    /// Small integer, atom, nil, or the internal non-value sentinel.
    Immediate,
    /// Legacy owning cons cell.
    Cons,
    /// Legacy boxed arbitrary-precision integer.
    BigInt,
    /// Legacy boxed floating-point value.
    Float,
    /// Legacy boxed ordinary reference.
    Ref,
    /// Legacy boxed reference with an external magic payload.
    MagicRef,
    /// Legacy boxed closure.
    Fun,
    /// Legacy boxed port identity.
    Port,
    /// Legacy boxed resource handle.
    Resource,
    /// Legacy boxed process identity.
    Pid,
    /// Legacy boxed tuple.
    Tuple,
    /// Legacy boxed flat map.
    FlatMap,
    /// Legacy structurally shared HAMT map.
    HamtMap,
    /// Legacy boxed whole-byte binary.
    Binary,
    /// Legacy boxed bitstring window.
    BitBinary,
    /// Legacy boxed binary match cursor.
    MatchContext,
    /// Legacy boxed native-record value.
    NativeRecord,
}

impl MigrationTermFamily {
    /// Every family in stable proof-report order.
    pub const ALL: [Self; 17] = [
        Self::Immediate,
        Self::Cons,
        Self::BigInt,
        Self::Float,
        Self::Ref,
        Self::MagicRef,
        Self::Fun,
        Self::Port,
        Self::Resource,
        Self::Pid,
        Self::Tuple,
        Self::FlatMap,
        Self::HamtMap,
        Self::Binary,
        Self::BitBinary,
        Self::MatchContext,
        Self::NativeRecord,
    ];

    /// Ownership and tracing work that this legacy family still requires.
    #[must_use]
    pub const fn obligation(self) -> LegacyFamilyObligation {
        match self {
            Self::Immediate => LegacyFamilyObligation::ImmediateNoOwner,
            Self::Cons | Self::Fun | Self::Tuple | Self::FlatMap | Self::NativeRecord => {
                LegacyFamilyObligation::TraceChildSlots
            }
            Self::MagicRef => {
                LegacyFamilyObligation::ExternalManifest(LegacyExternalManifestKind::Magic)
            }
            Self::Resource => {
                LegacyFamilyObligation::ExternalManifest(LegacyExternalManifestKind::Resource)
            }
            Self::Binary | Self::BitBinary | Self::MatchContext => {
                LegacyFamilyObligation::ExternalManifest(LegacyExternalManifestKind::Binary)
            }
            Self::HamtMap => LegacyFamilyObligation::DetachedOnly,
            Self::BigInt | Self::Float | Self::Ref | Self::Port | Self::Pid => {
                LegacyFamilyObligation::OwningWordOnly
            }
        }
    }

    /// Closed owner-descriptor metadata code for this non-immediate family.
    ///
    /// These codes never enter execution or object-header storage. They only
    /// classify the owner-level compatibility bridge while a family remains
    /// on the current owning representation.
    #[must_use]
    pub const fn owner_descriptor_code(self) -> Option<OwnerDescriptorFamilyCode> {
        match self {
            Self::Immediate => None,
            Self::Cons => Some(OwnerDescriptorFamilyCode::Cons),
            Self::BigInt => Some(OwnerDescriptorFamilyCode::BigInt),
            Self::Float => Some(OwnerDescriptorFamilyCode::Float),
            Self::Ref => Some(OwnerDescriptorFamilyCode::Ref),
            Self::MagicRef => Some(OwnerDescriptorFamilyCode::MagicRef),
            Self::Fun => Some(OwnerDescriptorFamilyCode::Fun),
            Self::Port => Some(OwnerDescriptorFamilyCode::Port),
            Self::Resource => Some(OwnerDescriptorFamilyCode::Resource),
            Self::Pid => Some(OwnerDescriptorFamilyCode::Pid),
            Self::Tuple => Some(OwnerDescriptorFamilyCode::Tuple),
            Self::FlatMap => Some(OwnerDescriptorFamilyCode::FlatMap),
            Self::HamtMap => Some(OwnerDescriptorFamilyCode::HamtMap),
            Self::Binary => Some(OwnerDescriptorFamilyCode::Binary),
            Self::BitBinary => Some(OwnerDescriptorFamilyCode::BitBinary),
            Self::MatchContext => Some(OwnerDescriptorFamilyCode::MatchContext),
            Self::NativeRecord => Some(OwnerDescriptorFamilyCode::NativeRecord),
        }
    }
}

/// Closed family metadata retained by the owner-descriptor compatibility bridge.
///
/// The numeric range is not part of `object-header-v1`. No value of this enum
/// can construct an execution or object-storage word.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum OwnerDescriptorFamilyCode {
    /// Legacy owning cons family.
    Cons = 0x80,
    /// Legacy owning bignum family.
    BigInt = 0x81,
    /// Legacy owning float family.
    Float = 0x82,
    /// Legacy owning reference family.
    Ref = 0x83,
    /// Legacy owning magic-reference family.
    MagicRef = 0x84,
    /// Legacy owning fun family.
    Fun = 0x85,
    /// Legacy owning port family.
    Port = 0x86,
    /// Legacy owning resource family.
    Resource = 0x87,
    /// Legacy owning pid family.
    Pid = 0x88,
    /// Legacy owning tuple family.
    Tuple = 0x89,
    /// Legacy owning flat-map family.
    FlatMap = 0x8a,
    /// Legacy owning HAMT-map family.
    HamtMap = 0x8b,
    /// Legacy owning binary family.
    Binary = 0x8c,
    /// Legacy owning bit-binary family.
    BitBinary = 0x8d,
    /// Legacy owning match-context family.
    MatchContext = 0x8e,
    /// Legacy owning native-record family.
    NativeRecord = 0x8f,
}

impl OwnerDescriptorFamilyCode {
    /// Every owner-descriptor family code in exact metadata order.
    pub const ALL: [Self; 16] = [
        Self::Cons,
        Self::BigInt,
        Self::Float,
        Self::Ref,
        Self::MagicRef,
        Self::Fun,
        Self::Port,
        Self::Resource,
        Self::Pid,
        Self::Tuple,
        Self::FlatMap,
        Self::HamtMap,
        Self::Binary,
        Self::BitBinary,
        Self::MatchContext,
        Self::NativeRecord,
    ];

    /// Exact metadata code.
    #[must_use]
    pub const fn code(self) -> u8 {
        self as u8
    }
}

/// Remaining work required when a legacy family is embedded in a mixed graph.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LegacyFamilyObligation {
    /// The immediate word owns nothing and must not enter a legacy-owner slot.
    ImmediateNoOwner,
    /// The legacy outer word owns storage but has no interior term slots.
    OwningWordOnly,
    /// Every mutable child slot must participate in collector rewriting.
    TraceChildSlots,
    /// The external payload will need the named owner-manifest lease after its
    /// non-owning descriptor is introduced.
    ExternalManifest(LegacyExternalManifestKind),
    /// The immutable interior may be retained only as a detached legacy owner.
    DetachedOnly,
}

/// Future external owner family required by a legacy leaf descriptor.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LegacyExternalManifestKind {
    /// Refcounted binary bytes retained by a binary-family lease.
    Binary,
    /// A type-erased Rust resource retained by a resource-family lease.
    Resource,
    /// An opaque compiled payload retained by a magic-family lease.
    Magic,
}

impl LegacyExternalManifestKind {
    /// Convert the narrow legacy obligation into the manifest nucleus kind.
    #[must_use]
    pub const fn lease_kind(self) -> ExternalLeaseKind {
        match self {
            Self::Binary => ExternalLeaseKind::Binary,
            Self::Resource => ExternalLeaseKind::Resource,
            Self::Magic => ExternalLeaseKind::Magic,
        }
    }
}

/// Why the legacy interior visitor rejected a term.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LegacyTraceFailure {
    /// An immediate owns no legacy object and exposes no child slots.
    ImmediateHasNoOwner,
    /// A shared HAMT interior cannot be rewritten by a process collector.
    DetachedOnlyHamt,
}

/// Zero-sized adapter for the temporary legacy family bridge.
///
/// The adapter accepts only the current owning [`Term`] type. It has no raw
/// word constructor, no migrated-word parameter, and no operation that can
/// mint a migrated value. `dreamvm-gc` retains it behind a mutable
/// `ProcessHeap` scope so admission and tracing use one heap authority.
///
/// A raw word cannot be smuggled into the adapter:
///
/// ```compile_fail
/// use dreamvm_term::LegacyFamilyBridge;
///
/// let bridge = LegacyFamilyBridge::claim_for_process_heap();
/// bridge.classify(&0_u64);
/// ```
#[doc(hidden)]
#[derive(Debug)]
pub struct LegacyFamilyBridge {
    _private: (),
}

impl LegacyFamilyBridge {
    /// Create the stateless adapter retained by one safe process-heap scope.
    #[must_use]
    pub const fn claim_for_process_heap() -> Self {
        Self { _private: () }
    }

    /// Classify one current owning term through the exhaustive family ledger.
    #[must_use]
    pub fn classify(&self, term: &Term) -> MigrationTermFamily {
        match crate::tagged::migration_family(term) {
            MigrationTermFamily::Immediate => MigrationTermFamily::Immediate,
            MigrationTermFamily::Cons => legacy_family::<ConsFamily>(MigrationTermFamily::Cons),
            MigrationTermFamily::BigInt => {
                legacy_family::<BigIntFamily>(MigrationTermFamily::BigInt)
            }
            MigrationTermFamily::Float => legacy_family::<FloatFamily>(MigrationTermFamily::Float),
            MigrationTermFamily::Ref => legacy_family::<RefFamily>(MigrationTermFamily::Ref),
            MigrationTermFamily::MagicRef => {
                legacy_family::<MagicRefFamily>(MigrationTermFamily::MagicRef)
            }
            MigrationTermFamily::Fun => legacy_family::<FunFamily>(MigrationTermFamily::Fun),
            MigrationTermFamily::Port => legacy_family::<PortFamily>(MigrationTermFamily::Port),
            MigrationTermFamily::Resource => {
                legacy_family::<ResourceFamily>(MigrationTermFamily::Resource)
            }
            MigrationTermFamily::Pid => legacy_family::<PidFamily>(MigrationTermFamily::Pid),
            MigrationTermFamily::Tuple => legacy_family::<TupleFamily>(MigrationTermFamily::Tuple),
            MigrationTermFamily::FlatMap => {
                legacy_family::<FlatMapFamily>(MigrationTermFamily::FlatMap)
            }
            MigrationTermFamily::HamtMap => {
                legacy_family::<HamtMapFamily>(MigrationTermFamily::HamtMap)
            }
            MigrationTermFamily::Binary => {
                legacy_family::<BinaryFamily>(MigrationTermFamily::Binary)
            }
            MigrationTermFamily::BitBinary => {
                legacy_family::<BitBinaryFamily>(MigrationTermFamily::BitBinary)
            }
            MigrationTermFamily::MatchContext => {
                legacy_family::<MatchContextFamily>(MigrationTermFamily::MatchContext)
            }
            MigrationTermFamily::NativeRecord => {
                legacy_family::<NativeRecordFamily>(MigrationTermFamily::NativeRecord)
            }
        }
    }

    /// Visit every rewritable interior slot of one legacy process owner.
    ///
    /// Immediates are not owners. HAMT interiors are immutable and
    /// structurally shared, so they are rejected rather than treated as an
    /// inert leaf. Every other family is handled explicitly, including legacy
    /// leaves whose external payload is retained through a manifest.
    ///
    /// # Errors
    ///
    /// Returns [`LegacyTraceFailure::ImmediateHasNoOwner`] for an immediate and
    /// [`LegacyTraceFailure::DetachedOnlyHamt`] for a shared HAMT.
    pub fn visit_process_child_slots(
        &self,
        term: &mut Term,
        visit: &mut dyn FnMut(&mut Term),
    ) -> Result<(), LegacyTraceFailure> {
        match self.classify(term) {
            MigrationTermFamily::Immediate => Err(LegacyTraceFailure::ImmediateHasNoOwner),
            MigrationTermFamily::HamtMap => Err(LegacyTraceFailure::DetachedOnlyHamt),
            MigrationTermFamily::Cons => {
                let ReprViewMut::Cons(head, tail) = term.view_mut() else {
                    unreachable!("legacy family changed between classification and trace")
                };
                visit(head);
                visit(tail);
                Ok(())
            }
            MigrationTermFamily::Tuple => {
                let ReprViewMut::Tuple(elements) = term.view_mut() else {
                    unreachable!("legacy family changed between classification and trace")
                };
                for element in elements {
                    visit(element);
                }
                Ok(())
            }
            MigrationTermFamily::FlatMap => {
                let ReprViewMut::Map(map) = term.view_mut() else {
                    unreachable!("legacy family changed between classification and trace")
                };
                for (key, value) in map.entries_mut() {
                    visit(key);
                    visit(value);
                }
                Ok(())
            }
            MigrationTermFamily::Fun => {
                let ReprViewMut::Fun(closure) = term.view_mut() else {
                    unreachable!("legacy family changed between classification and trace")
                };
                for captured in &mut closure.env {
                    visit(captured);
                }
                Ok(())
            }
            MigrationTermFamily::NativeRecord => {
                let ReprViewMut::NativeRecord(record) = term.view_mut() else {
                    unreachable!("legacy family changed between classification and trace")
                };
                for (_, value) in &mut record.fields {
                    visit(value);
                }
                Ok(())
            }
            MigrationTermFamily::BigInt
            | MigrationTermFamily::Float
            | MigrationTermFamily::Ref
            | MigrationTermFamily::MagicRef
            | MigrationTermFamily::Port
            | MigrationTermFamily::Resource
            | MigrationTermFamily::Pid
            | MigrationTermFamily::Binary
            | MigrationTermFamily::BitBinary
            | MigrationTermFamily::MatchContext => Ok(()),
        }
    }
}

const _: () = assert!(std::mem::size_of::<LegacyFamilyBridge>() == 0);

// This trait is the one-way deletion boundary. A V1 family migration removes
// its implementation. Any stale legacy classifier arm still calling
// `legacy_family::<ThatFamily>` then fails its trait bound at compile time.
trait LegacyFamilyMarker {}

#[inline(always)]
fn legacy_family<F: LegacyFamilyMarker>(family: MigrationTermFamily) -> MigrationTermFamily {
    family
}

macro_rules! legacy_families {
    ($($family:ident),+ $(,)?) => {
        $(
            struct $family;
            impl LegacyFamilyMarker for $family {}
        )+
    };
}

legacy_families!(
    ConsFamily,
    BigIntFamily,
    FloatFamily,
    RefFamily,
    MagicRefFamily,
    FunFamily,
    PortFamily,
    ResourceFamily,
    PidFamily,
    TupleFamily,
    FlatMapFamily,
    HamtMapFamily,
    BinaryFamily,
    BitBinaryFamily,
    MatchContextFamily,
    NativeRecordFamily,
);

#[cfg(test)]
mod tests {
    use std::any::Any;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;
    use crate::{
        AtomIndex, ErasedResource, FunClosure, FunKind, MagicPayload, NativeRecord, Pid, Port, Ref,
        ResourceRef,
    };

    struct TestResource(AtomicBool);

    impl ErasedResource for TestResource {
        fn is_closed(&self) -> bool {
            self.0.load(Ordering::Relaxed)
        }

        fn force_close(&self) {
            self.0.store(true, Ordering::Relaxed);
        }

        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    fn atom(name: &str) -> AtomIndex {
        AtomIndex::pack(name.parse().expect("valid atom"), 0, 0)
    }

    fn identities() -> (Pid, Port, Ref) {
        let node = erly_symbols::Atom::known("bridge@dreamvm.test");
        (
            Pid::external(erly_symbols::Pid::new(node.clone(), 1, 0, 3)),
            Port::external(erly_symbols::Port::new(node.clone(), 2, 3)),
            Ref::external(erly_symbols::Ref::new(node, 3, &[7, 0, 0]).expect("valid reference")),
        )
    }

    #[test]
    fn classifier_covers_every_current_family_and_obligation() {
        let bridge = LegacyFamilyBridge::claim_for_process_heap();
        let (pid, port, reference) = identities();
        let terms = vec![
            (Term::int(1), MigrationTermFamily::Immediate),
            (
                Term::cons(Term::int(1), Term::nil()),
                MigrationTermFamily::Cons,
            ),
            (
                Term::bigint(num_bigint::BigInt::from(i128::MAX)),
                MigrationTermFamily::BigInt,
            ),
            (Term::float(1.5), MigrationTermFamily::Float),
            (Term::reference(reference.clone()), MigrationTermFamily::Ref),
            (
                Term::magic_reference(reference, MagicPayload::new(Arc::new(7_u64))),
                MigrationTermFamily::MagicRef,
            ),
            (
                Term::fun(FunClosure {
                    module: atom("bridge"),
                    function: atom("fun"),
                    arity: 0,
                    fun_label: 0,
                    env: Vec::new(),
                    index: 0,
                    old_index: 0,
                    old_uniq: 0,
                    new_uniq: None,
                    kind: FunKind::Local,
                    creator: None,
                }),
                MigrationTermFamily::Fun,
            ),
            (Term::port(port), MigrationTermFamily::Port),
            (
                Term::resource(ResourceRef::from_erased(
                    Arc::new(TestResource(AtomicBool::new(false))),
                    "test::TestResource",
                )),
                MigrationTermFamily::Resource,
            ),
            (Term::pid(pid), MigrationTermFamily::Pid),
            (Term::tuple(Vec::new()), MigrationTermFamily::Tuple),
            (
                Term::map_from_pairs(vec![(Term::int(1), Term::int(2))]),
                MigrationTermFamily::FlatMap,
            ),
            (
                Term::hamt_map(std::iter::once((Term::int(1), Term::int(2))).collect()),
                MigrationTermFamily::HamtMap,
            ),
            (Term::binary(vec![1, 2, 3]), MigrationTermFamily::Binary),
            (
                Term::bitstring(Arc::from([0b1010_0000_u8].as_slice()), 0, 3),
                MigrationTermFamily::BitBinary,
            ),
            (
                Term::match_context(crate::BinaryMatchContext::from_bytes(Arc::from([
                    1_u8, 2, 3,
                ]))),
                MigrationTermFamily::MatchContext,
            ),
            (
                Term::native_record(NativeRecord {
                    module: atom("bridge"),
                    name: atom("record"),
                    is_exported: false,
                    fields: Vec::new(),
                }),
                MigrationTermFamily::NativeRecord,
            ),
        ];

        assert_eq!(terms.len(), MigrationTermFamily::ALL.len());
        for (term, expected) in terms {
            assert_eq!(bridge.classify(&term), expected);
        }

        assert_eq!(
            MigrationTermFamily::Immediate.obligation(),
            LegacyFamilyObligation::ImmediateNoOwner
        );
        assert_eq!(
            MigrationTermFamily::Tuple.obligation(),
            LegacyFamilyObligation::TraceChildSlots
        );
        assert_eq!(
            MigrationTermFamily::HamtMap.obligation(),
            LegacyFamilyObligation::DetachedOnly
        );
        assert_eq!(
            MigrationTermFamily::MagicRef.obligation(),
            LegacyFamilyObligation::ExternalManifest(LegacyExternalManifestKind::Magic)
        );
        assert_eq!(
            MigrationTermFamily::Binary.obligation(),
            LegacyFamilyObligation::ExternalManifest(LegacyExternalManifestKind::Binary)
        );
        assert_eq!(
            MigrationTermFamily::Resource.obligation(),
            LegacyFamilyObligation::ExternalManifest(LegacyExternalManifestKind::Resource)
        );

        let owning_word_only = [
            MigrationTermFamily::BigInt,
            MigrationTermFamily::Float,
            MigrationTermFamily::Ref,
            MigrationTermFamily::Port,
            MigrationTermFamily::Pid,
        ];
        assert_eq!(
            MigrationTermFamily::ALL
                .into_iter()
                .filter(|family| { family.obligation() == LegacyFamilyObligation::OwningWordOnly })
                .collect::<Vec<_>>(),
            owning_word_only
        );

        let binary_manifest = [
            MigrationTermFamily::Binary,
            MigrationTermFamily::BitBinary,
            MigrationTermFamily::MatchContext,
        ];
        assert_eq!(
            MigrationTermFamily::ALL
                .into_iter()
                .filter(|family| {
                    family.obligation()
                        == LegacyFamilyObligation::ExternalManifest(
                            LegacyExternalManifestKind::Binary,
                        )
                })
                .collect::<Vec<_>>(),
            binary_manifest
        );
    }

    #[test]
    fn owner_descriptor_codes_are_closed_metadata_outside_word_storage() {
        let design = include_str!("../../../docs/design/term/term-heap-kernel-migration.md");
        assert!(design.contains(OWNER_DESCRIPTOR_FAMILY_DESIGN_ANCHOR));

        let codes = OwnerDescriptorFamilyCode::ALL
            .into_iter()
            .map(OwnerDescriptorFamilyCode::code)
            .collect::<Vec<_>>();
        assert_eq!(codes, (0x80_u8..=0x8f).collect::<Vec<_>>());
        assert_eq!(MigrationTermFamily::Immediate.owner_descriptor_code(), None);

        let families = MigrationTermFamily::ALL
            .into_iter()
            .filter(|family| *family != MigrationTermFamily::Immediate)
            .collect::<Vec<_>>();
        assert_eq!(families.len(), OwnerDescriptorFamilyCode::ALL.len());
        for (family, code) in families.into_iter().zip(OwnerDescriptorFamilyCode::ALL) {
            assert_eq!(family.owner_descriptor_code(), Some(code));
        }
    }

    #[test]
    fn trace_visits_every_ordinary_container_slot() {
        let bridge = LegacyFamilyBridge::claim_for_process_heap();
        let mut terms = [
            Term::cons(Term::int(1), Term::int(2)),
            Term::tuple(vec![Term::int(1), Term::int(2)]),
            Term::map_from_pairs(vec![(Term::int(1), Term::int(2))]),
            Term::fun(FunClosure {
                module: atom("bridge"),
                function: atom("fun"),
                arity: 0,
                fun_label: 0,
                env: vec![Term::int(1), Term::int(2)],
                index: 0,
                old_index: 0,
                old_uniq: 0,
                new_uniq: None,
                kind: FunKind::Local,
                creator: None,
            }),
            Term::native_record(NativeRecord {
                module: atom("bridge"),
                name: atom("record"),
                is_exported: false,
                fields: vec![(atom("a"), Term::int(1)), (atom("b"), Term::int(2))],
            }),
        ];
        let expected = [2, 2, 2, 2, 2];

        for (term, expected_count) in terms.iter_mut().zip(expected) {
            let mut count = 0;
            bridge
                .visit_process_child_slots(term, &mut |slot| {
                    count += 1;
                    *slot = Term::int(99);
                })
                .expect("ordinary container is traceable");
            assert_eq!(count, expected_count);
        }
    }

    #[test]
    fn immediate_and_hamt_are_visibly_rejected_by_process_trace() {
        let bridge = LegacyFamilyBridge::claim_for_process_heap();
        let mut immediate = Term::int(1);
        assert_eq!(
            bridge.visit_process_child_slots(&mut immediate, &mut |_| {}),
            Err(LegacyTraceFailure::ImmediateHasNoOwner)
        );

        let mut hamt = Term::hamt_map(std::iter::once((Term::int(1), Term::int(2))).collect());
        assert_eq!(
            bridge.visit_process_child_slots(&mut hamt, &mut |_| {}),
            Err(LegacyTraceFailure::DetachedOnlyHamt)
        );
    }

    #[test]
    fn adapter_remains_zero_sized() {
        assert_eq!(std::mem::size_of::<LegacyFamilyBridge>(), 0);
    }
}
