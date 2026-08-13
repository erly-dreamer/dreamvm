//! Detached persistent map for the currently portable root universe.
//!
//! This module is a private production precursor. It owns no process word and
//! exposes no runtime facade. The store admits only portable immediates and
//! sealed local Fragment roots for tuples, cons cells, finite floats, and
//! canonical bignums from one exact VM. Immutable HAMT nodes path-copy across
//! versions while each semantic key and value remains one independently
//! retireable Fragment cohort.

use core::fmt;
use core::hash::{BuildHasher, Hash, Hasher};
use core::mem::{align_of, size_of};
use std::collections::hash_map::RandomState;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

#[cfg(test)]
use std::cell::Cell;

use num_bigint::{BigInt as NumBigInt, Sign as NumBigIntSign};

use crate::VmIdentityDomain;
use crate::atom_registry;

use super::fragment_lifecycle::RootResolutionRejection;
use super::persistent_map::{PersistentRoot, PersistentRootProjection, PortableImmediate};
use super::structural_fragment::{
    FragmentBackingV1, FragmentBigIntLimbs, FragmentBigIntSign, FragmentNumericProjection,
    FragmentProjectionRejection, ResolvedFragmentRoot,
};
use super::{
    DecodedFragmentStorageWord, FragmentObjectShape, FragmentStorageWordError, SMALL_MAX, SMALL_MIN,
};

const HAMT_BITS: u32 = 5;
const HAMT_FANOUT: usize = 1 << HAMT_BITS;
const HAMT_MASK: u64 = (HAMT_FANOUT as u64) - 1;
const HAMT_LEVELS: usize = 13;
const MAX_CURSOR_FRAMES: usize = HAMT_LEVELS + 1;

/// Closed family inventory used by persistent-map admission.
///
/// This enum carries no term or owner. Its exhaustive match keeps the admitted
/// universe explicit without depending on the temporary legacy family bridge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PersistentMapTermFamily {
    Small,
    Atom,
    Nil,
    NonValue,
    Cons,
    BigInt,
    Float,
    Ref,
    MagicRef,
    Fun,
    Port,
    Resource,
    Pid,
    Tuple,
    FlatMap,
    HamtMap,
    Binary,
    BitBinary,
    MatchContext,
    NativeRecord,
}

impl PersistentMapTermFamily {
    const ALL: [Self; 20] = [
        Self::Small,
        Self::Atom,
        Self::Nil,
        Self::NonValue,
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
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PersistentMapFamilyAdmission {
    PortableImmediate,
    FragmentScalar,
    FragmentCompound,
    Rejected(PersistentMapDeferredFamily),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PersistentMapDeferredFamily {
    InternalSentinel,
    IdentityLease,
    MagicManifest,
    CallableLease,
    ResourceManifest,
    NestedMapSemanticKernel,
    BinarySemanticKernel,
    MatchCursorLease,
    NativeRecordSemanticKernel,
}

const fn persistent_map_family_admission(
    family: PersistentMapTermFamily,
) -> PersistentMapFamilyAdmission {
    match family {
        PersistentMapTermFamily::Small
        | PersistentMapTermFamily::Atom
        | PersistentMapTermFamily::Nil => PersistentMapFamilyAdmission::PortableImmediate,
        PersistentMapTermFamily::Cons | PersistentMapTermFamily::Tuple => {
            PersistentMapFamilyAdmission::FragmentCompound
        }
        PersistentMapTermFamily::NonValue => {
            PersistentMapFamilyAdmission::Rejected(PersistentMapDeferredFamily::InternalSentinel)
        }
        PersistentMapTermFamily::BigInt | PersistentMapTermFamily::Float => {
            PersistentMapFamilyAdmission::FragmentScalar
        }
        PersistentMapTermFamily::Ref
        | PersistentMapTermFamily::Port
        | PersistentMapTermFamily::Pid => {
            PersistentMapFamilyAdmission::Rejected(PersistentMapDeferredFamily::IdentityLease)
        }
        PersistentMapTermFamily::MagicRef => {
            PersistentMapFamilyAdmission::Rejected(PersistentMapDeferredFamily::MagicManifest)
        }
        PersistentMapTermFamily::Fun => {
            PersistentMapFamilyAdmission::Rejected(PersistentMapDeferredFamily::CallableLease)
        }
        PersistentMapTermFamily::Resource => {
            PersistentMapFamilyAdmission::Rejected(PersistentMapDeferredFamily::ResourceManifest)
        }
        PersistentMapTermFamily::FlatMap | PersistentMapTermFamily::HamtMap => {
            PersistentMapFamilyAdmission::Rejected(
                PersistentMapDeferredFamily::NestedMapSemanticKernel,
            )
        }
        PersistentMapTermFamily::Binary | PersistentMapTermFamily::BitBinary => {
            PersistentMapFamilyAdmission::Rejected(
                PersistentMapDeferredFamily::BinarySemanticKernel,
            )
        }
        PersistentMapTermFamily::MatchContext => {
            PersistentMapFamilyAdmission::Rejected(PersistentMapDeferredFamily::MatchCursorLease)
        }
        PersistentMapTermFamily::NativeRecord => PersistentMapFamilyAdmission::Rejected(
            PersistentMapDeferredFamily::NativeRecordSemanticKernel,
        ),
    }
}

/// Exact failure before publication of a new immutable map version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum PersistentMapRejection {
    ForeignStoreScope,
    ForeignFragmentRoot,
    InvalidFragmentRoot,
    InvalidFragmentProjection,
    InvalidFragmentWord,
    NonCanonicalSmallInteger,
    NonCanonicalBoxedInteger,
    NonFiniteFloat,
    UnknownCanonicalAtom {
        index: u32,
    },
    CyclicFragmentGraph,
    SharedFragmentCohort {
        strong_count: usize,
    },
    AliasedIndependentCohorts,
    DuplicateKey,
    MissingKey,
    CursorDepthExceeded,
    CounterOverflow,
    #[cfg(test)]
    FaultInjected(PersistentMapFault),
}

impl fmt::Display for PersistentMapRejection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ForeignStoreScope => {
                formatter.write_str("persistent map scope belongs to another VM")
            }
            Self::ForeignFragmentRoot => {
                formatter.write_str("persistent root belongs to another VM")
            }
            Self::InvalidFragmentRoot => {
                formatter.write_str("persistent Fragment root no longer resolves")
            }
            Self::InvalidFragmentProjection => {
                formatter.write_str("persistent Fragment graph projection is invalid")
            }
            Self::InvalidFragmentWord => {
                formatter.write_str("persistent Fragment graph contains an invalid field word")
            }
            Self::NonCanonicalSmallInteger => formatter
                .write_str("persistent map semantic source exposed a non-i61 small integer"),
            Self::NonCanonicalBoxedInteger => formatter
                .write_str("persistent map semantic source exposed an i61 integer as a bignum"),
            Self::NonFiniteFloat => {
                formatter.write_str("persistent map semantic source exposed a nonfinite float")
            }
            Self::UnknownCanonicalAtom { index } => write!(
                formatter,
                "Fragment atom index {index} is absent from the canonical registry"
            ),
            Self::CyclicFragmentGraph => formatter.write_str("persistent Fragment graph is cyclic"),
            Self::SharedFragmentCohort { strong_count } => write!(
                formatter,
                "persistent Fragment cohort has {strong_count} strong owners"
            ),
            Self::AliasedIndependentCohorts => formatter
                .write_str("independently replaceable persistent roots share one Fragment cohort"),
            Self::DuplicateKey => {
                formatter.write_str("persistent map input contains an exact duplicate key")
            }
            Self::MissingKey => formatter.write_str("persistent map update key is absent"),
            Self::CursorDepthExceeded => {
                formatter.write_str("persistent map cursor exceeded its closed depth bound")
            }
            Self::CounterOverflow => {
                formatter.write_str("persistent map observation counter overflow")
            }
            #[cfg(test)]
            Self::FaultInjected(stage) => write!(formatter, "persistent map fault at {stage:?}"),
        }
    }
}

impl std::error::Error for PersistentMapRejection {}

impl From<RootResolutionRejection> for PersistentMapRejection {
    fn from(_: RootResolutionRejection) -> Self {
        Self::InvalidFragmentRoot
    }
}

impl From<FragmentProjectionRejection> for PersistentMapRejection {
    fn from(_: FragmentProjectionRejection) -> Self {
        Self::InvalidFragmentProjection
    }
}

impl From<FragmentStorageWordError> for PersistentMapRejection {
    fn from(_: FragmentStorageWordError) -> Self {
        Self::InvalidFragmentWord
    }
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PersistentMapFault {
    AfterSemanticValidation,
    AfterEntryConstruction,
    RebuildLevel(usize),
    BeforePublication,
}

#[cfg(test)]
std::thread_local! {
    static ARMED_FAULT: Cell<Option<PersistentMapFault>> = const { Cell::new(None) };
}

#[cfg(test)]
fn arm_fault(fault: PersistentMapFault) {
    ARMED_FAULT.with(|armed| {
        assert!(
            armed.replace(Some(fault)).is_none(),
            "persistent map fault already armed"
        );
    });
}

#[cfg(test)]
fn inject_fault(stage: PersistentMapFault) -> Result<(), PersistentMapRejection> {
    ARMED_FAULT.with(|armed| {
        if armed.get() == Some(stage) {
            armed.set(None);
            Err(PersistentMapRejection::FaultInjected(stage))
        } else {
            Ok(())
        }
    })
}

#[cfg(not(test))]
#[inline]
fn inject_fault(_stage: ()) -> Result<(), PersistentMapRejection> {
    Ok(())
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct SemanticWork {
    object_visits: u64,
    field_visits: u64,
    mixer_finishes: u64,
    exact_comparisons: u64,
    task_peak_len: u64,
    task_capacity: u64,
    digest_peak_len: u64,
    digest_capacity: u64,
    memo_peak_len: u64,
    memo_capacity: u64,
    equality_stack_peak_len: u64,
    equality_stack_capacity: u64,
    equality_seen_peak_len: u64,
    equality_seen_capacity: u64,
    scratch_peak_known_payload_bytes: u64,
    hash_table_bucket_layout_unavailable: bool,
    allocator_header_bytes_unavailable: bool,
}

impl SemanticWork {
    fn checked_add(self, other: Self) -> Result<Self, PersistentMapRejection> {
        Ok(Self {
            object_visits: self
                .object_visits
                .checked_add(other.object_visits)
                .ok_or(PersistentMapRejection::CounterOverflow)?,
            field_visits: self
                .field_visits
                .checked_add(other.field_visits)
                .ok_or(PersistentMapRejection::CounterOverflow)?,
            mixer_finishes: self
                .mixer_finishes
                .checked_add(other.mixer_finishes)
                .ok_or(PersistentMapRejection::CounterOverflow)?,
            exact_comparisons: self
                .exact_comparisons
                .checked_add(other.exact_comparisons)
                .ok_or(PersistentMapRejection::CounterOverflow)?,
            task_peak_len: self.task_peak_len.max(other.task_peak_len),
            task_capacity: self.task_capacity.max(other.task_capacity),
            digest_peak_len: self.digest_peak_len.max(other.digest_peak_len),
            digest_capacity: self.digest_capacity.max(other.digest_capacity),
            memo_peak_len: self.memo_peak_len.max(other.memo_peak_len),
            memo_capacity: self.memo_capacity.max(other.memo_capacity),
            equality_stack_peak_len: self
                .equality_stack_peak_len
                .max(other.equality_stack_peak_len),
            equality_stack_capacity: self
                .equality_stack_capacity
                .max(other.equality_stack_capacity),
            equality_seen_peak_len: self
                .equality_seen_peak_len
                .max(other.equality_seen_peak_len),
            equality_seen_capacity: self
                .equality_seen_capacity
                .max(other.equality_seen_capacity),
            scratch_peak_known_payload_bytes: self
                .scratch_peak_known_payload_bytes
                .max(other.scratch_peak_known_payload_bytes),
            hash_table_bucket_layout_unavailable: self.hash_table_bucket_layout_unavailable
                || other.hash_table_bucket_layout_unavailable,
            allocator_header_bytes_unavailable: self.allocator_header_bytes_unavailable
                || other.allocator_header_bytes_unavailable,
        })
    }
}

fn usize_u64(value: usize) -> Result<u64, PersistentMapRejection> {
    u64::try_from(value).map_err(|_| PersistentMapRejection::CounterOverflow)
}

fn payload_bytes(capacity: usize, element_bytes: usize) -> Result<u64, PersistentMapRejection> {
    usize_u64(
        capacity
            .checked_mul(element_bytes)
            .ok_or(PersistentMapRejection::CounterOverflow)?,
    )
}

/// One canonical immediate integer.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct CanonicalSmall(i64);

impl CanonicalSmall {
    fn new(value: i64) -> Result<Self, PersistentMapRejection> {
        PortableImmediate::small(value)
            .map(|_| Self(value))
            .map_err(|_| PersistentMapRejection::NonCanonicalSmallInteger)
    }

    fn value(self) -> i64 {
        self.0
    }
}

/// Borrowed canonical boxed-integer semantics from either selected owner.
///
/// Both arms expose one sign and the same little-endian `u64` limb stream.
/// Construction revalidates the nonempty, high-nonzero, outside-i61 contract
/// before equality or routing can observe the value. This keeps the adapter
/// allocation-free and prevents source representation from entering key
/// identity.
#[derive(Clone, Copy)]
enum CanonicalBigInt<'source> {
    NumBigInt(&'source NumBigInt),
    Fragment {
        negative: bool,
        limbs: FragmentBigIntLimbs<'source>,
    },
}

impl<'source> CanonicalBigInt<'source> {
    fn new(value: &'source NumBigInt) -> Result<Self, PersistentMapRejection> {
        let negative = match value.sign() {
            NumBigIntSign::Minus => true,
            NumBigIntSign::Plus => false,
            NumBigIntSign::NoSign => {
                return Err(PersistentMapRejection::NonCanonicalBoxedInteger);
            }
        };
        let limb_count = value.iter_u64_digits().len();
        let high = value
            .iter_u64_digits()
            .next_back()
            .filter(|high| *high != 0)
            .ok_or(PersistentMapRejection::NonCanonicalBoxedInteger)?;
        let low = value
            .iter_u64_digits()
            .next()
            .ok_or(PersistentMapRejection::NonCanonicalBoxedInteger)?;
        Self::validate_range(negative, limb_count, low, high)?;
        Ok(Self::NumBigInt(value))
    }

    fn from_fragment(
        sign: FragmentBigIntSign,
        limbs: FragmentBigIntLimbs<'source>,
    ) -> Result<Self, PersistentMapRejection> {
        let negative = matches!(sign, FragmentBigIntSign::Negative);
        let limb_count = limbs.len();
        let high = limbs
            .get(limb_count.saturating_sub(1))
            .filter(|high| *high != 0)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        let low = limbs
            .get(0)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        Self::validate_range(negative, limb_count, low, high)?;
        Ok(Self::Fragment { negative, limbs })
    }

    fn validate_range(
        negative: bool,
        limb_count: usize,
        low: u64,
        high: u64,
    ) -> Result<(), PersistentMapRejection> {
        if limb_count == 0 || high == 0 {
            return Err(PersistentMapRejection::NonCanonicalBoxedInteger);
        }
        let canonical_limit = if negative {
            SMALL_MIN.unsigned_abs()
        } else {
            SMALL_MAX as u64
        };
        if limb_count == 1 && low <= canonical_limit {
            return Err(PersistentMapRejection::NonCanonicalBoxedInteger);
        }
        Ok(())
    }

    fn negative(self) -> bool {
        match self {
            Self::NumBigInt(value) => matches!(value.sign(), NumBigIntSign::Minus),
            Self::Fragment { negative, .. } => negative,
        }
    }

    fn limb_count(self) -> usize {
        match self {
            Self::NumBigInt(value) => value.iter_u64_digits().len(),
            Self::Fragment { limbs, .. } => limbs.len(),
        }
    }
}

impl PartialEq for CanonicalBigInt<'_> {
    fn eq(&self, other: &Self) -> bool {
        if self.negative() != other.negative() || self.limb_count() != other.limb_count() {
            return false;
        }
        match (*self, *other) {
            (Self::NumBigInt(left), Self::NumBigInt(right)) => left == right,
            (Self::NumBigInt(left), Self::Fragment { limbs: right, .. }) => {
                left.iter_u64_digits().eq(right.iter())
            }
            (Self::Fragment { limbs: left, .. }, Self::NumBigInt(right)) => {
                left.iter().eq(right.iter_u64_digits())
            }
            (Self::Fragment { limbs: left, .. }, Self::Fragment { limbs: right, .. }) => {
                left.iter().eq(right.iter())
            }
        }
    }
}

impl Eq for CanonicalBigInt<'_> {}

impl Hash for CanonicalBigInt<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.negative().hash(state);
        self.limb_count().hash(state);
        match *self {
            Self::NumBigInt(value) => {
                for limb in value.iter_u64_digits() {
                    limb.hash(state);
                }
            }
            Self::Fragment { limbs, .. } => {
                for limb in limbs.iter() {
                    limb.hash(state);
                }
            }
        }
    }
}

/// Raw bits of one finite BEAM float.
///
/// Keeping the bits preserves exact signed-zero identity for equality and the
/// store-private routing hash. Public `phash` and `phash2` are separate cores.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct ExactFiniteFloat(u64);

impl ExactFiniteFloat {
    fn new(value: f64) -> Result<Self, PersistentMapRejection> {
        Self::from_bits(value.to_bits())
    }

    fn from_bits(bits: u64) -> Result<Self, PersistentMapRejection> {
        if !f64::from_bits(bits).is_finite() {
            return Err(PersistentMapRejection::NonFiniteFloat);
        }
        Ok(Self(bits))
    }
}

enum SemanticScalar<'source> {
    Small(CanonicalSmall),
    BigInt(CanonicalBigInt<'source>),
    Float(ExactFiniteFloat),
    Atom(&'source str),
    Nil,
}

enum SemanticValue<'source, Object> {
    Scalar(SemanticScalar<'source>),
    Object(Object),
}

/// One private typed source for exact admitted-universe map-key semantics.
///
/// Store nodes never retain this interface. Adapters project one borrowed
/// root into typed scalars and immutable tuple or cons objects. Boxed numeric
/// roots and descendants become scalars before entering the object walk. The
/// routing hash and equality walkers below are shared by every adapter, so
/// adding the legacy `Term` and scoped execution projections cannot fork
/// semantics.
trait ExactMapKeySemanticSource {
    type Object: Copy + Eq + Hash;

    fn root_value(&self) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection>;

    fn object_shape(
        &self,
        object: Self::Object,
    ) -> Result<FragmentObjectShape, PersistentMapRejection>;

    fn object_arity(&self, object: Self::Object) -> Result<usize, PersistentMapRejection>;

    fn object_field_value(
        &self,
        object: Self::Object,
        index: usize,
    ) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection>;
}

fn immediate_value(immediate: &PortableImmediate) -> SemanticValue<'_, ResolvedFragmentRoot> {
    if let Some(value) = immediate.as_small() {
        SemanticValue::Scalar(SemanticScalar::Small(
            CanonicalSmall::new(value).expect("PortableImmediate small is canonical i61"),
        ))
    } else if let Some(atom) = immediate.as_atom() {
        SemanticValue::Scalar(SemanticScalar::Atom(atom.as_str()))
    } else {
        debug_assert!(immediate.is_nil());
        SemanticValue::Scalar(SemanticScalar::Nil)
    }
}

enum PersistentSemanticProjection<'root> {
    Inline(&'root PortableImmediate),
    Fragment {
        backing: &'root FragmentBackingV1,
        root: ResolvedFragmentRoot,
    },
}

struct PersistentRootSemanticSource<'root> {
    projection: PersistentSemanticProjection<'root>,
}

impl<'root> PersistentRootSemanticSource<'root> {
    fn new(root: &'root PersistentRoot) -> Result<Self, PersistentMapRejection> {
        let projection = match root.project()? {
            PersistentRootProjection::Inline(immediate) => {
                PersistentSemanticProjection::Inline(immediate)
            }
            PersistentRootProjection::Fragment { backing, resolved } => {
                PersistentSemanticProjection::Fragment {
                    backing,
                    root: resolved,
                }
            }
        };
        Ok(Self { projection })
    }

    #[cfg(test)]
    fn fragment_projection(backing: &'root FragmentBackingV1, root: ResolvedFragmentRoot) -> Self {
        Self {
            projection: PersistentSemanticProjection::Fragment { backing, root },
        }
    }

    fn backing(&self) -> Result<&FragmentBackingV1, PersistentMapRejection> {
        match self.projection {
            PersistentSemanticProjection::Fragment { backing, .. } => Ok(backing),
            PersistentSemanticProjection::Inline(_) => {
                Err(PersistentMapRejection::InvalidFragmentProjection)
            }
        }
    }

    fn fragment_value(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<SemanticValue<'_, ResolvedFragmentRoot>, PersistentMapRejection> {
        match resolved.shape() {
            FragmentObjectShape::Tuple | FragmentObjectShape::Cons => {
                Ok(SemanticValue::Object(resolved))
            }
            FragmentObjectShape::Float | FragmentObjectShape::BigInt => {
                match self.backing()?.numeric_projection(resolved)? {
                    FragmentNumericProjection::FloatBits(bits) => Ok(SemanticValue::Scalar(
                        SemanticScalar::Float(ExactFiniteFloat::from_bits(bits)?),
                    )),
                    FragmentNumericProjection::BigInt { sign, limbs } => Ok(SemanticValue::Scalar(
                        SemanticScalar::BigInt(CanonicalBigInt::from_fragment(sign, limbs)?),
                    )),
                }
            }
            FragmentObjectShape::Ref
            | FragmentObjectShape::Port
            | FragmentObjectShape::Pid
            | FragmentObjectShape::NativeRecord
            | FragmentObjectShape::Binary
            | FragmentObjectShape::BitBinary
            | FragmentObjectShape::Resource
            | FragmentObjectShape::MagicRef => {
                Err(PersistentMapRejection::InvalidFragmentProjection)
            }
        }
    }
}

impl ExactMapKeySemanticSource for PersistentRootSemanticSource<'_> {
    type Object = ResolvedFragmentRoot;

    fn root_value(&self) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
        match self.projection {
            PersistentSemanticProjection::Inline(immediate) => Ok(immediate_value(immediate)),
            PersistentSemanticProjection::Fragment { root, .. } => self.fragment_value(root),
        }
    }

    fn object_shape(
        &self,
        object: Self::Object,
    ) -> Result<FragmentObjectShape, PersistentMapRejection> {
        self.backing()?;
        match object.shape() {
            FragmentObjectShape::Tuple | FragmentObjectShape::Cons => Ok(object.shape()),
            FragmentObjectShape::Float | FragmentObjectShape::BigInt => {
                Err(PersistentMapRejection::InvalidFragmentProjection)
            }
            FragmentObjectShape::Ref
            | FragmentObjectShape::Port
            | FragmentObjectShape::Pid
            | FragmentObjectShape::NativeRecord
            | FragmentObjectShape::Binary
            | FragmentObjectShape::BitBinary
            | FragmentObjectShape::Resource
            | FragmentObjectShape::MagicRef => {
                Err(PersistentMapRejection::InvalidFragmentProjection)
            }
        }
    }

    fn object_arity(&self, object: Self::Object) -> Result<usize, PersistentMapRejection> {
        Ok(self.backing()?.object_fields(object)?.len())
    }

    fn object_field_value(
        &self,
        object: Self::Object,
        index: usize,
    ) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
        let backing = self.backing()?;
        let field = *backing
            .object_fields(object)?
            .get(index)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        match field.decode()? {
            DecodedFragmentStorageWord::Small(value) => Ok(SemanticValue::Scalar(
                SemanticScalar::Small(CanonicalSmall::new(value)?),
            )),
            DecodedFragmentStorageWord::Atom(index) => atom_registry::resolve(index)
                .map(|entry| SemanticValue::Scalar(SemanticScalar::Atom(entry.name())))
                .ok_or(PersistentMapRejection::UnknownCanonicalAtom { index }),
            DecodedFragmentStorageWord::Nil => Ok(SemanticValue::Scalar(SemanticScalar::Nil)),
            DecodedFragmentStorageWord::Local(reference) => {
                self.fragment_value(backing.resolve_reference(reference)?)
            }
            DecodedFragmentStorageWord::Header(_) => {
                Err(PersistentMapRejection::InvalidFragmentWord)
            }
        }
    }
}

fn scalar_equal(left: &SemanticScalar<'_>, right: &SemanticScalar<'_>) -> bool {
    match (left, right) {
        (SemanticScalar::Small(left), SemanticScalar::Small(right)) => left == right,
        (SemanticScalar::BigInt(left), SemanticScalar::BigInt(right)) => left == right,
        (SemanticScalar::Float(left), SemanticScalar::Float(right)) => left == right,
        (SemanticScalar::Atom(left), SemanticScalar::Atom(right)) => left == right,
        (SemanticScalar::Nil, SemanticScalar::Nil) => true,
        _ => false,
    }
}

fn hash_scalar(
    routing: &RandomState,
    scalar: &SemanticScalar<'_>,
    work: &mut SemanticWork,
) -> Result<u64, PersistentMapRejection> {
    let mut hasher = routing.build_hasher();
    match scalar {
        SemanticScalar::Small(value) => {
            0_u8.hash(&mut hasher);
            value.value().hash(&mut hasher);
        }
        SemanticScalar::BigInt(value) => {
            1_u8.hash(&mut hasher);
            value.hash(&mut hasher);
        }
        SemanticScalar::Float(value) => {
            2_u8.hash(&mut hasher);
            value.hash(&mut hasher);
        }
        SemanticScalar::Atom(name) => {
            3_u8.hash(&mut hasher);
            name.hash(&mut hasher);
        }
        SemanticScalar::Nil => 4_u8.hash(&mut hasher),
    }
    work.mixer_finishes = work
        .mixer_finishes
        .checked_add(1)
        .ok_or(PersistentMapRejection::CounterOverflow)?;
    Ok(hasher.finish())
}

#[derive(Clone, Copy)]
enum HashMemo {
    Visiting,
    Done(u64),
}

enum HashTask<Object> {
    Object(Object),
    Field {
        object: Object,
        index: usize,
    },
    Finish {
        object: Object,
        shape: FragmentObjectShape,
        arity: usize,
    },
}

fn record_hash_scratch<Object>(
    work: &mut SemanticWork,
    tasks: &Vec<HashTask<Object>>,
    task_peak_len: usize,
    digests: &Vec<u64>,
    digest_peak_len: usize,
    memo: &HashMap<Object, HashMemo>,
    memo_peak_len: usize,
) -> Result<(), PersistentMapRejection> {
    work.task_peak_len = usize_u64(task_peak_len)?;
    work.task_capacity = usize_u64(tasks.capacity())?;
    work.digest_peak_len = usize_u64(digest_peak_len)?;
    work.digest_capacity = usize_u64(digests.capacity())?;
    work.memo_peak_len = usize_u64(memo_peak_len)?;
    work.memo_capacity = usize_u64(memo.capacity())?;
    let task_bytes = payload_bytes(tasks.capacity(), size_of::<HashTask<Object>>())?;
    let digest_bytes = payload_bytes(digests.capacity(), size_of::<u64>())?;
    let memo_bytes = payload_bytes(memo.capacity(), size_of::<(Object, HashMemo)>())?;
    work.scratch_peak_known_payload_bytes = task_bytes
        .checked_add(digest_bytes)
        .and_then(|bytes| bytes.checked_add(memo_bytes))
        .ok_or(PersistentMapRejection::CounterOverflow)?;
    work.hash_table_bucket_layout_unavailable = true;
    work.allocator_header_bytes_unavailable = true;
    Ok(())
}

enum EqualityTask<'left, 'right, LeftObject, RightObject> {
    Values(
        SemanticValue<'left, LeftObject>,
        SemanticValue<'right, RightObject>,
    ),
    Finish(LeftObject, RightObject),
}

#[derive(Clone, Copy)]
enum EqualityVisit {
    Visiting,
    Done,
}

fn record_equality_scratch<LeftObject, RightObject>(
    work: &mut SemanticWork,
    stack: &Vec<EqualityTask<'_, '_, LeftObject, RightObject>>,
    stack_peak_len: usize,
    seen: &HashMap<(LeftObject, RightObject), EqualityVisit>,
    seen_peak_len: usize,
) -> Result<(), PersistentMapRejection> {
    work.equality_stack_peak_len = usize_u64(stack_peak_len)?;
    work.equality_stack_capacity = usize_u64(stack.capacity())?;
    work.equality_seen_peak_len = usize_u64(seen_peak_len)?;
    work.equality_seen_capacity = usize_u64(seen.capacity())?;
    work.scratch_peak_known_payload_bytes = payload_bytes(
        stack.capacity(),
        size_of::<EqualityTask<'_, '_, LeftObject, RightObject>>(),
    )?
    .checked_add(payload_bytes(
        seen.capacity(),
        size_of::<((LeftObject, RightObject), EqualityVisit)>(),
    )?)
    .ok_or(PersistentMapRejection::CounterOverflow)?;
    work.hash_table_bucket_layout_unavailable = true;
    work.allocator_header_bytes_unavailable = true;
    Ok(())
}

fn exact_semantic_hash<Source>(
    routing: &RandomState,
    source: &Source,
) -> Result<(u64, SemanticWork), PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource,
{
    let mut work = SemanticWork::default();
    let root = source.root_value()?;
    let SemanticValue::Object(root) = root else {
        let SemanticValue::Scalar(scalar) = root else {
            unreachable!()
        };
        return Ok((hash_scalar(routing, &scalar, &mut work)?, work));
    };
    let mut tasks = vec![HashTask::Object(root)];
    let mut digests = Vec::new();
    let mut memo = HashMap::<Source::Object, HashMemo>::new();
    let mut task_peak_len = tasks.len();
    let mut digest_peak_len = 0;
    let mut memo_peak_len = 0;

    while let Some(task) = tasks.pop() {
        match task {
            HashTask::Object(object) => {
                match memo.get(&object).copied() {
                    Some(HashMemo::Visiting) => {
                        return Err(PersistentMapRejection::CyclicFragmentGraph);
                    }
                    Some(HashMemo::Done(digest)) => {
                        digests.push(digest);
                        continue;
                    }
                    None => {}
                }
                memo.insert(object, HashMemo::Visiting);
                let shape = source.object_shape(object)?;
                let arity = source.object_arity(object)?;
                work.object_visits = work
                    .object_visits
                    .checked_add(1)
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
                work.field_visits = work
                    .field_visits
                    .checked_add(
                        u64::try_from(arity)
                            .map_err(|_| PersistentMapRejection::CounterOverflow)?,
                    )
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
                tasks.push(HashTask::Finish {
                    object,
                    shape,
                    arity,
                });
                tasks.extend(
                    (0..arity)
                        .rev()
                        .map(|index| HashTask::Field { object, index }),
                );
            }
            HashTask::Field { object, index } => match source.object_field_value(object, index)? {
                SemanticValue::Scalar(scalar) => {
                    digests.push(hash_scalar(routing, &scalar, &mut work)?);
                }
                SemanticValue::Object(object) => tasks.push(HashTask::Object(object)),
            },
            HashTask::Finish {
                object,
                shape,
                arity,
            } => {
                let first = digests
                    .len()
                    .checked_sub(arity)
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                let children = digests.split_off(first);
                let mut hasher = routing.build_hasher();
                match shape {
                    FragmentObjectShape::Tuple => 5_u8.hash(&mut hasher),
                    FragmentObjectShape::Cons => 6_u8.hash(&mut hasher),
                    FragmentObjectShape::Float | FragmentObjectShape::BigInt => {
                        return Err(PersistentMapRejection::InvalidFragmentProjection);
                    }
                    FragmentObjectShape::Ref
                    | FragmentObjectShape::Port
                    | FragmentObjectShape::Pid
                    | FragmentObjectShape::NativeRecord
                    | FragmentObjectShape::Binary
                    | FragmentObjectShape::BitBinary
                    | FragmentObjectShape::Resource
                    | FragmentObjectShape::MagicRef => {
                        return Err(PersistentMapRejection::InvalidFragmentProjection);
                    }
                }
                arity.hash(&mut hasher);
                for digest in children {
                    digest.hash(&mut hasher);
                }
                let digest = hasher.finish();
                work.mixer_finishes = work
                    .mixer_finishes
                    .checked_add(1)
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
                memo.insert(object, HashMemo::Done(digest));
                digests.push(digest);
            }
        }
        task_peak_len = task_peak_len.max(tasks.len());
        digest_peak_len = digest_peak_len.max(digests.len());
        memo_peak_len = memo_peak_len.max(memo.len());
    }

    if digests.len() != 1 {
        return Err(PersistentMapRejection::InvalidFragmentProjection);
    }
    record_hash_scratch(
        &mut work,
        &tasks,
        task_peak_len,
        &digests,
        digest_peak_len,
        &memo,
        memo_peak_len,
    )?;
    Ok((digests[0], work))
}

fn semantic_hash(
    routing: &RandomState,
    root: &PersistentRoot,
) -> Result<(u64, SemanticWork), PersistentMapRejection> {
    exact_semantic_hash(routing, &PersistentRootSemanticSource::new(root)?)
}

fn exact_semantic_equal<Left, Right>(
    left_source: &Left,
    right_source: &Right,
) -> Result<(bool, SemanticWork), PersistentMapRejection>
where
    Left: ExactMapKeySemanticSource,
    Right: ExactMapKeySemanticSource,
{
    let mut work = SemanticWork::default();
    let mut stack = vec![EqualityTask::Values(
        left_source.root_value()?,
        right_source.root_value()?,
    )];
    let mut seen = HashMap::<(Left::Object, Right::Object), EqualityVisit>::new();
    let mut stack_peak_len = stack.len();
    let mut seen_peak_len = 0;
    let mut equal = true;

    while let Some(task) = stack.pop() {
        let EqualityTask::Values(left_value, right_value) = task else {
            let EqualityTask::Finish(left_object, right_object) = task else {
                unreachable!()
            };
            seen.insert((left_object, right_object), EqualityVisit::Done);
            continue;
        };
        work.exact_comparisons = work
            .exact_comparisons
            .checked_add(1)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        match (left_value, right_value) {
            (SemanticValue::Scalar(left_scalar), SemanticValue::Scalar(right_scalar)) => {
                if !scalar_equal(&left_scalar, &right_scalar) {
                    equal = false;
                    break;
                }
            }
            (SemanticValue::Object(left_object), SemanticValue::Object(right_object)) => {
                if left_source.object_shape(left_object)?
                    != right_source.object_shape(right_object)?
                {
                    equal = false;
                    break;
                }
                let pair = (left_object, right_object);
                match seen.get(&pair).copied() {
                    Some(EqualityVisit::Visiting) => {
                        return Err(PersistentMapRejection::CyclicFragmentGraph);
                    }
                    Some(EqualityVisit::Done) => continue,
                    None => {
                        seen.insert(pair, EqualityVisit::Visiting);
                    }
                }
                let left_arity = left_source.object_arity(left_object)?;
                let right_arity = right_source.object_arity(right_object)?;
                if left_arity != right_arity {
                    equal = false;
                    break;
                }
                work.object_visits = work
                    .object_visits
                    .checked_add(2)
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
                work.field_visits = work
                    .field_visits
                    .checked_add(
                        u64::try_from(left_arity)
                            .map_err(|_| PersistentMapRejection::CounterOverflow)?
                            .checked_mul(2)
                            .ok_or(PersistentMapRejection::CounterOverflow)?,
                    )
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
                stack.push(EqualityTask::Finish(left_object, right_object));
                for index in (0..left_arity).rev() {
                    stack.push(EqualityTask::Values(
                        left_source.object_field_value(left_object, index)?,
                        right_source.object_field_value(right_object, index)?,
                    ));
                }
            }
            (SemanticValue::Scalar(_), SemanticValue::Object(_))
            | (SemanticValue::Object(_), SemanticValue::Scalar(_)) => {
                equal = false;
                break;
            }
        }
        stack_peak_len = stack_peak_len.max(stack.len());
        seen_peak_len = seen_peak_len.max(seen.len());
    }
    record_equality_scratch(&mut work, &stack, stack_peak_len, &seen, seen_peak_len)?;
    Ok((equal, work))
}

fn semantic_equal(
    left: &PersistentRoot,
    right: &PersistentRoot,
) -> Result<(bool, SemanticWork), PersistentMapRejection> {
    exact_semantic_equal(
        &PersistentRootSemanticSource::new(left)?,
        &PersistentRootSemanticSource::new(right)?,
    )
}

struct PersistentKey {
    root: PersistentRoot,
    hash: u64,
}

struct PersistentEntry {
    key: Arc<PersistentKey>,
    value: PersistentRoot,
}

struct BranchNode {
    bitmap: u32,
    children: Box<[Arc<PersistentNode>]>,
}

struct CollisionNode {
    hash: u64,
    entries: Box<[Arc<PersistentEntry>]>,
}

enum PersistentNode {
    Leaf(Arc<PersistentEntry>),
    Branch(BranchNode),
    Collision(CollisionNode),
}

const _: () = {
    assert!(size_of::<Arc<PersistentNode>>() == 8);
    assert!(align_of::<Arc<PersistentNode>>() == 8);
    assert!(size_of::<PersistentKey>() == 40);
    assert!(align_of::<PersistentKey>() == 8);
    assert!(size_of::<PersistentEntry>() == 40);
    assert!(align_of::<PersistentEntry>() == 8);
    assert!(size_of::<BranchNode>() == 24);
    assert!(align_of::<BranchNode>() == 8);
    assert!(size_of::<CollisionNode>() == 24);
    assert!(align_of::<CollisionNode>() == 8);
};

fn hash_chunk(hash: u64, depth: usize) -> u32 {
    debug_assert!(depth < HAMT_LEVELS);
    let shift = u32::try_from(depth).expect("HAMT depth fits u32") * HAMT_BITS;
    ((hash >> shift) & HAMT_MASK) as u32
}

fn chunk_bit(hash: u64, depth: usize) -> u32 {
    1_u32 << hash_chunk(hash, depth)
}

fn bitmap_index(bitmap: u32, bit: u32) -> usize {
    (bitmap & bit.wrapping_sub(1)).count_ones() as usize
}

fn merge_terminals(
    left: Arc<PersistentNode>,
    left_hash: u64,
    right: Arc<PersistentNode>,
    right_hash: u64,
    depth: usize,
) -> Result<Arc<PersistentNode>, PersistentMapRejection> {
    debug_assert_ne!(left_hash, right_hash);
    let mut shared_chunks = Vec::new();
    let mut level = depth;
    while level < HAMT_LEVELS {
        let left_bit = chunk_bit(left_hash, level);
        let right_bit = chunk_bit(right_hash, level);
        if left_bit != right_bit {
            let (bitmap, children): (u32, Box<[Arc<PersistentNode>]>) = if left_bit < right_bit {
                (left_bit | right_bit, vec![left, right].into_boxed_slice())
            } else {
                (left_bit | right_bit, vec![right, left].into_boxed_slice())
            };
            let mut merged = Arc::new(PersistentNode::Branch(BranchNode { bitmap, children }));
            for bit in shared_chunks.into_iter().rev() {
                merged = Arc::new(PersistentNode::Branch(BranchNode {
                    bitmap: bit,
                    children: vec![merged].into_boxed_slice(),
                }));
            }
            return Ok(merged);
        }
        shared_chunks.push(left_bit);
        level += 1;
    }
    Err(PersistentMapRejection::InvalidFragmentProjection)
}

struct PathFrame {
    branch: Arc<PersistentNode>,
    bit: u32,
    index: usize,
}

enum ProbeTerminal {
    MissingBranch {
        branch: Arc<PersistentNode>,
        bit: u32,
        index: usize,
    },
    Leaf {
        entry: Arc<PersistentEntry>,
        matched: bool,
    },
    Collision {
        node: Arc<PersistentNode>,
        match_index: Option<usize>,
    },
    Empty,
}

struct Probe {
    path: Vec<PathFrame>,
    terminal: ProbeTerminal,
    work: SemanticWork,
}

fn probe(
    root: Option<&Arc<PersistentNode>>,
    key: &PersistentRoot,
    hash: u64,
) -> Result<Probe, PersistentMapRejection> {
    let Some(mut node) = root.cloned() else {
        return Ok(Probe {
            path: Vec::new(),
            terminal: ProbeTerminal::Empty,
            work: SemanticWork::default(),
        });
    };
    let mut path = Vec::with_capacity(HAMT_LEVELS);
    let mut depth = 0;
    let mut work = SemanticWork::default();

    loop {
        match node.as_ref() {
            PersistentNode::Leaf(entry) => {
                if entry.key.hash == hash {
                    let (equal, equality_work) = semantic_equal(&entry.key.root, key)?;
                    work = work.checked_add(equality_work)?;
                    if equal {
                        return Ok(Probe {
                            path,
                            terminal: ProbeTerminal::Leaf {
                                entry: entry.clone(),
                                matched: true,
                            },
                            work,
                        });
                    }
                }
                return Ok(Probe {
                    path,
                    terminal: ProbeTerminal::Leaf {
                        entry: entry.clone(),
                        matched: false,
                    },
                    work,
                });
            }
            PersistentNode::Collision(collision) => {
                let mut match_index = None;
                if collision.hash == hash {
                    for (index, entry) in collision.entries.iter().enumerate() {
                        let (equal, equality_work) = semantic_equal(&entry.key.root, key)?;
                        work = work.checked_add(equality_work)?;
                        if equal {
                            match_index = Some(index);
                            break;
                        }
                    }
                }
                return Ok(Probe {
                    path,
                    terminal: ProbeTerminal::Collision {
                        node: node.clone(),
                        match_index,
                    },
                    work,
                });
            }
            PersistentNode::Branch(branch) => {
                if depth >= HAMT_LEVELS {
                    return Err(PersistentMapRejection::CursorDepthExceeded);
                }
                let bit = chunk_bit(hash, depth);
                let index = bitmap_index(branch.bitmap, bit);
                if branch.bitmap & bit == 0 {
                    return Ok(Probe {
                        path,
                        terminal: ProbeTerminal::MissingBranch {
                            branch: node.clone(),
                            bit,
                            index,
                        },
                        work,
                    });
                }
                let child = branch
                    .children
                    .get(index)
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
                    .clone();
                path.push(PathFrame {
                    branch: node,
                    bit,
                    index,
                });
                node = child;
                depth += 1;
            }
        }
    }
}

fn replace_branch_child(
    frame: &PathFrame,
    child: Arc<PersistentNode>,
) -> Result<Arc<PersistentNode>, PersistentMapRejection> {
    let PersistentNode::Branch(branch) = frame.branch.as_ref() else {
        return Err(PersistentMapRejection::InvalidFragmentProjection);
    };
    if branch.bitmap & frame.bit == 0 || frame.index >= branch.children.len() {
        return Err(PersistentMapRejection::InvalidFragmentProjection);
    }
    let mut children = branch.children.to_vec();
    children[frame.index] = child;
    Ok(Arc::new(PersistentNode::Branch(BranchNode {
        bitmap: branch.bitmap,
        children: children.into_boxed_slice(),
    })))
}

fn insert_branch_child(
    branch_node: &Arc<PersistentNode>,
    bit: u32,
    index: usize,
    child: Arc<PersistentNode>,
) -> Result<Arc<PersistentNode>, PersistentMapRejection> {
    let PersistentNode::Branch(branch) = branch_node.as_ref() else {
        return Err(PersistentMapRejection::InvalidFragmentProjection);
    };
    if branch.bitmap & bit != 0 || index > branch.children.len() {
        return Err(PersistentMapRejection::InvalidFragmentProjection);
    }
    let mut children = Vec::with_capacity(branch.children.len() + 1);
    children.extend_from_slice(&branch.children[..index]);
    children.push(child);
    children.extend_from_slice(&branch.children[index..]);
    Ok(Arc::new(PersistentNode::Branch(BranchNode {
        bitmap: branch.bitmap | bit,
        children: children.into_boxed_slice(),
    })))
}

#[allow(
    clippy::explicit_counter_loop,
    reason = "the counter exists only in test builds for deterministic rebuild faults"
)]
fn rebuild_path(
    path: &[PathFrame],
    mut child: Arc<PersistentNode>,
) -> Result<Arc<PersistentNode>, PersistentMapRejection> {
    #[cfg(test)]
    let mut rebuilt = 0;
    for frame in path.iter().rev() {
        #[cfg(test)]
        {
            inject_fault(PersistentMapFault::RebuildLevel(rebuilt))?;
            rebuilt += 1;
        }
        child = replace_branch_child(frame, child)?;
    }
    Ok(child)
}

fn collapse_allowed(node: &PersistentNode) -> bool {
    matches!(node, PersistentNode::Leaf(_) | PersistentNode::Collision(_))
}

#[allow(
    clippy::explicit_counter_loop,
    reason = "the counter exists only in test builds for deterministic rebuild faults"
)]
fn rebuild_removal(
    path: &[PathFrame],
    mut child: Option<Arc<PersistentNode>>,
) -> Result<Option<Arc<PersistentNode>>, PersistentMapRejection> {
    #[cfg(test)]
    let mut rebuilt = 0;
    for frame in path.iter().rev() {
        #[cfg(test)]
        {
            inject_fault(PersistentMapFault::RebuildLevel(rebuilt))?;
            rebuilt += 1;
        }
        let PersistentNode::Branch(branch) = frame.branch.as_ref() else {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        };
        let mut children = branch.children.to_vec();
        let bitmap;
        if let Some(replacement) = child {
            if frame.index >= children.len() {
                return Err(PersistentMapRejection::InvalidFragmentProjection);
            }
            children[frame.index] = replacement;
            bitmap = branch.bitmap;
        } else {
            if frame.index >= children.len() || branch.bitmap & frame.bit == 0 {
                return Err(PersistentMapRejection::InvalidFragmentProjection);
            }
            children.remove(frame.index);
            bitmap = branch.bitmap & !frame.bit;
        }
        child = match children.len() {
            0 => None,
            1 if collapse_allowed(children[0].as_ref()) => Some(children.remove(0)),
            _ => Some(Arc::new(PersistentNode::Branch(BranchNode {
                bitmap,
                children: children.into_boxed_slice(),
            }))),
        };
    }
    Ok(child)
}

fn ensure_vm_and_exclusive(
    vm: &VmIdentityDomain,
    root: &PersistentRoot,
) -> Result<(), PersistentMapRejection> {
    if !root.belongs_to_vm(vm) {
        return Err(PersistentMapRejection::ForeignFragmentRoot);
    }
    if !root.has_exclusive_fragment_backing() {
        return Err(PersistentMapRejection::SharedFragmentCohort {
            strong_count: root.fragment_backing_strong_count().unwrap_or(0),
        });
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PutPolicy {
    LastWins,
    RejectDuplicate,
    UpdateExisting,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct PersistentMapOperationReport {
    semantic_work: SemanticWork,
    path_depth: usize,
    inserted: bool,
    replaced: bool,
    removed: bool,
}

struct PersistentMapMutation {
    store: PersistentMapStore,
    report: PersistentMapOperationReport,
}

/// One private immutable HAMT over closed portable roots.
#[derive(Clone)]
pub(super) struct PersistentMapStore {
    vm: VmIdentityDomain,
    routing: RandomState,
    root: Option<Arc<PersistentNode>>,
    len: usize,
}

const _: () = {
    assert!(size_of::<PersistentNode>() == 32);
    assert!(align_of::<PersistentNode>() == 8);
    assert!(size_of::<PersistentMapStore>() == 40);
    assert!(align_of::<PersistentMapStore>() == 8);
};

impl PersistentMapStore {
    fn new(vm: VmIdentityDomain) -> Self {
        Self {
            vm,
            routing: RandomState::new(),
            root: None,
            len: 0,
        }
    }

    pub(super) fn from_pairs_last_wins<I>(
        vm: VmIdentityDomain,
        pairs: I,
    ) -> Result<Self, PersistentMapRejection>
    where
        I: IntoIterator<Item = (PersistentRoot, PersistentRoot)>,
    {
        Self::from_pairs(vm, pairs, PutPolicy::LastWins)
    }

    fn from_pairs_reject_duplicates<I>(
        vm: VmIdentityDomain,
        pairs: I,
    ) -> Result<Self, PersistentMapRejection>
    where
        I: IntoIterator<Item = (PersistentRoot, PersistentRoot)>,
    {
        Self::from_pairs(vm, pairs, PutPolicy::RejectDuplicate)
    }

    fn from_pairs<I>(
        vm: VmIdentityDomain,
        pairs: I,
        policy: PutPolicy,
    ) -> Result<Self, PersistentMapRejection>
    where
        I: IntoIterator<Item = (PersistentRoot, PersistentRoot)>,
    {
        let mut store = Self::new(vm.clone());
        for (key, value) in pairs {
            let mutation = {
                let scope = store.scope(&vm)?;
                scope.put_with_policy(key, value, policy)?
            };
            store = mutation.store;
        }
        Ok(store)
    }

    fn len(&self) -> usize {
        self.len
    }

    fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn scope<'store, 'vm>(
        &'store self,
        vm: &'vm VmIdentityDomain,
    ) -> Result<PersistentMapScope<'store, 'vm>, PersistentMapRejection> {
        if !self.belongs_to_vm(vm) {
            return Err(PersistentMapRejection::ForeignStoreScope);
        }
        Ok(PersistentMapScope { store: self, vm })
    }

    fn cursor(&self) -> Result<PersistentMapCursor, PersistentMapRejection> {
        PersistentMapCursor::new(self.root.clone())
    }

    pub(super) fn belongs_to_vm(&self, vm: &VmIdentityDomain) -> bool {
        self.vm.same_vm(vm)
    }

    pub(super) fn vm_domain(&self) -> &VmIdentityDomain {
        &self.vm
    }

    pub(super) fn observe(&self) -> Result<PersistentMapObservation, PersistentMapRejection> {
        PersistentMapObservation::measure(self)
    }

    /// External leases reachable through the currently closed root universe.
    ///
    /// `PersistentRoot` can currently contain only portable immediates or the
    /// exact canonical Fragment backing. Neither admitted form has a
    /// binary-vheap lease. This explicit result is the seam the B5 scanner
    /// consumes; admitting another root form must update this proof before the
    /// broad HAMT family can leave typed deferral.
    pub(super) fn external_lease_observation(&self) -> PersistentMapExternalLeaseObservation {
        let _ = self;
        PersistentMapExternalLeaseObservation::default()
    }
}

struct PersistentMapScope<'store, 'vm> {
    store: &'store PersistentMapStore,
    vm: &'vm VmIdentityDomain,
}

struct PersistentMapLookup {
    entry: Arc<PersistentEntry>,
}

impl PersistentMapLookup {
    fn key(&self) -> &PersistentRoot {
        &self.entry.key.root
    }

    fn value(&self) -> &PersistentRoot {
        &self.entry.value
    }
}

impl PersistentMapScope<'_, '_> {
    fn get(
        &self,
        key: &PersistentRoot,
    ) -> Result<(Option<PersistentMapLookup>, PersistentMapOperationReport), PersistentMapRejection>
    {
        if !key.belongs_to_vm(self.vm) {
            return Err(PersistentMapRejection::ForeignFragmentRoot);
        }
        let (hash, hash_work) = semantic_hash(&self.store.routing, key)?;
        let probe = probe(self.store.root.as_ref(), key, hash)?;
        let found = match &probe.terminal {
            ProbeTerminal::Leaf {
                entry,
                matched: true,
            } => Some(PersistentMapLookup {
                entry: entry.clone(),
            }),
            ProbeTerminal::Collision {
                node,
                match_index: Some(index),
            } => {
                let PersistentNode::Collision(collision) = node.as_ref() else {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                };
                Some(PersistentMapLookup {
                    entry: collision
                        .entries
                        .get(*index)
                        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
                        .clone(),
                })
            }
            _ => None,
        };
        Ok((
            found,
            PersistentMapOperationReport {
                semantic_work: hash_work.checked_add(probe.work)?,
                path_depth: probe.path.len(),
                ..PersistentMapOperationReport::default()
            },
        ))
    }

    fn put(
        &self,
        key: PersistentRoot,
        value: PersistentRoot,
    ) -> Result<PersistentMapMutation, PersistentMapRejection> {
        self.put_with_policy(key, value, PutPolicy::LastWins)
    }

    fn put_reject_duplicate(
        &self,
        key: PersistentRoot,
        value: PersistentRoot,
    ) -> Result<PersistentMapMutation, PersistentMapRejection> {
        self.put_with_policy(key, value, PutPolicy::RejectDuplicate)
    }

    fn update_existing(
        &self,
        key: PersistentRoot,
        value: PersistentRoot,
    ) -> Result<PersistentMapMutation, PersistentMapRejection> {
        self.put_with_policy(key, value, PutPolicy::UpdateExisting)
    }

    fn put_with_policy(
        &self,
        key: PersistentRoot,
        value: PersistentRoot,
        policy: PutPolicy,
    ) -> Result<PersistentMapMutation, PersistentMapRejection> {
        if !key.belongs_to_vm(self.vm) || !value.belongs_to_vm(self.vm) {
            return Err(PersistentMapRejection::ForeignFragmentRoot);
        }
        let (hash, key_hash_work) = semantic_hash(&self.store.routing, &key)?;
        let (_, value_hash_work) = semantic_hash(&self.store.routing, &value)?;
        let probe = probe(self.store.root.as_ref(), &key, hash)?;
        let mut report = PersistentMapOperationReport {
            semantic_work: key_hash_work
                .checked_add(value_hash_work)?
                .checked_add(probe.work)?,
            path_depth: probe.path.len(),
            ..PersistentMapOperationReport::default()
        };

        let existing = match &probe.terminal {
            ProbeTerminal::Leaf {
                entry,
                matched: true,
            } => Some((entry.clone(), None)),
            ProbeTerminal::Collision {
                node,
                match_index: Some(index),
            } => {
                let PersistentNode::Collision(collision) = node.as_ref() else {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                };
                Some((
                    collision
                        .entries
                        .get(*index)
                        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
                        .clone(),
                    Some(*index),
                ))
            }
            _ => None,
        };

        if let Some((retained, collision_index)) = existing {
            if policy == PutPolicy::RejectDuplicate {
                return Err(PersistentMapRejection::DuplicateKey);
            }
            drop(key);
            if retained.key.root.shares_fragment_backing_with(&value) {
                return Err(PersistentMapRejection::AliasedIndependentCohorts);
            }
            ensure_vm_and_exclusive(self.vm, &value)?;
            #[cfg(test)]
            inject_fault(PersistentMapFault::AfterSemanticValidation)?;
            let replacement = Arc::new(PersistentEntry {
                key: retained.key.clone(),
                value,
            });
            #[cfg(test)]
            inject_fault(PersistentMapFault::AfterEntryConstruction)?;
            let terminal = if let Some(index) = collision_index {
                let ProbeTerminal::Collision { node, .. } = &probe.terminal else {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                };
                let PersistentNode::Collision(collision) = node.as_ref() else {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                };
                let mut entries = collision.entries.to_vec();
                entries[index] = replacement;
                Arc::new(PersistentNode::Collision(CollisionNode {
                    hash: collision.hash,
                    entries: entries.into_boxed_slice(),
                }))
            } else {
                Arc::new(PersistentNode::Leaf(replacement))
            };
            let root = rebuild_path(&probe.path, terminal)?;
            #[cfg(test)]
            inject_fault(PersistentMapFault::BeforePublication)?;
            report.replaced = true;
            return Ok(PersistentMapMutation {
                store: PersistentMapStore {
                    vm: self.store.vm.clone(),
                    routing: self.store.routing.clone(),
                    root: Some(root),
                    len: self.store.len,
                },
                report,
            });
        }

        if policy == PutPolicy::UpdateExisting {
            return Err(PersistentMapRejection::MissingKey);
        }
        if key.shares_fragment_backing_with(&value) {
            return Err(PersistentMapRejection::AliasedIndependentCohorts);
        }
        ensure_vm_and_exclusive(self.vm, &key)?;
        ensure_vm_and_exclusive(self.vm, &value)?;
        #[cfg(test)]
        inject_fault(PersistentMapFault::AfterSemanticValidation)?;
        let entry = Arc::new(PersistentEntry {
            key: Arc::new(PersistentKey { root: key, hash }),
            value,
        });
        let leaf = Arc::new(PersistentNode::Leaf(entry));
        #[cfg(test)]
        inject_fault(PersistentMapFault::AfterEntryConstruction)?;

        let terminal = match &probe.terminal {
            ProbeTerminal::Empty => leaf,
            ProbeTerminal::MissingBranch { branch, bit, index } => {
                insert_branch_child(branch, *bit, *index, leaf)?
            }
            ProbeTerminal::Leaf {
                entry: existing,
                matched: false,
            } => {
                if existing.key.hash == hash {
                    let PersistentNode::Leaf(new_entry) = leaf.as_ref() else {
                        unreachable!("new entry is a leaf")
                    };
                    Arc::new(PersistentNode::Collision(CollisionNode {
                        hash,
                        entries: vec![existing.clone(), new_entry.clone()].into_boxed_slice(),
                    }))
                } else {
                    let existing_node = Arc::new(PersistentNode::Leaf(existing.clone()));
                    merge_terminals(
                        existing_node,
                        existing.key.hash,
                        leaf,
                        hash,
                        probe.path.len(),
                    )?
                }
            }
            ProbeTerminal::Leaf { matched: true, .. } => {
                return Err(PersistentMapRejection::InvalidFragmentProjection);
            }
            ProbeTerminal::Collision {
                node,
                match_index: None,
            } => {
                let PersistentNode::Collision(collision) = node.as_ref() else {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                };
                if collision.hash == hash {
                    let mut entries = collision.entries.to_vec();
                    let PersistentNode::Leaf(new_entry) = leaf.as_ref() else {
                        unreachable!("new entry is a leaf")
                    };
                    entries.push(new_entry.clone());
                    Arc::new(PersistentNode::Collision(CollisionNode {
                        hash,
                        entries: entries.into_boxed_slice(),
                    }))
                } else {
                    merge_terminals(node.clone(), collision.hash, leaf, hash, probe.path.len())?
                }
            }
            ProbeTerminal::Collision {
                match_index: Some(_),
                ..
            } => return Err(PersistentMapRejection::InvalidFragmentProjection),
        };
        let root = rebuild_path(&probe.path, terminal)?;
        #[cfg(test)]
        inject_fault(PersistentMapFault::BeforePublication)?;
        report.inserted = true;
        Ok(PersistentMapMutation {
            store: PersistentMapStore {
                vm: self.store.vm.clone(),
                routing: self.store.routing.clone(),
                root: Some(root),
                len: self
                    .store
                    .len
                    .checked_add(1)
                    .ok_or(PersistentMapRejection::CounterOverflow)?,
            },
            report,
        })
    }

    fn remove(
        &self,
        key: &PersistentRoot,
    ) -> Result<PersistentMapMutation, PersistentMapRejection> {
        if !key.belongs_to_vm(self.vm) {
            return Err(PersistentMapRejection::ForeignFragmentRoot);
        }
        let (hash, hash_work) = semantic_hash(&self.store.routing, key)?;
        let probe = probe(self.store.root.as_ref(), key, hash)?;
        let mut report = PersistentMapOperationReport {
            semantic_work: hash_work.checked_add(probe.work)?,
            path_depth: probe.path.len(),
            ..PersistentMapOperationReport::default()
        };
        let terminal = match &probe.terminal {
            ProbeTerminal::Leaf { matched: true, .. } => Some(None),
            ProbeTerminal::Collision {
                node,
                match_index: Some(index),
            } => {
                let PersistentNode::Collision(collision) = node.as_ref() else {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                };
                let mut entries = collision.entries.to_vec();
                entries.remove(*index);
                let replacement = match entries.len() {
                    0 => None,
                    1 => Some(Arc::new(PersistentNode::Leaf(entries.remove(0)))),
                    _ => Some(Arc::new(PersistentNode::Collision(CollisionNode {
                        hash: collision.hash,
                        entries: entries.into_boxed_slice(),
                    }))),
                };
                Some(replacement)
            }
            _ => None,
        };
        let Some(terminal) = terminal else {
            return Ok(PersistentMapMutation {
                store: self.store.clone(),
                report,
            });
        };
        let root = rebuild_removal(&probe.path, terminal)?;
        #[cfg(test)]
        inject_fault(PersistentMapFault::BeforePublication)?;
        report.removed = true;
        Ok(PersistentMapMutation {
            store: PersistentMapStore {
                vm: self.store.vm.clone(),
                routing: self.store.routing.clone(),
                root,
                len: self
                    .store
                    .len
                    .checked_sub(1)
                    .ok_or(PersistentMapRejection::CounterOverflow)?,
            },
            report,
        })
    }
}

struct CursorFrame {
    node: Arc<PersistentNode>,
    next: usize,
}

/// Owning O(depth) traversal state over one immutable store version.
struct PersistentMapCursor {
    frames: Vec<CursorFrame>,
    current: Option<Arc<PersistentEntry>>,
    maximum_frames_seen: usize,
}

const _: () = {
    assert!(size_of::<CursorFrame>() == 16);
    assert!(align_of::<CursorFrame>() == 8);
    assert!(size_of::<PersistentMapCursor>() == 40);
    assert!(align_of::<PersistentMapCursor>() == 8);
};

impl PersistentMapCursor {
    fn new(root: Option<Arc<PersistentNode>>) -> Result<Self, PersistentMapRejection> {
        let mut cursor = Self {
            frames: Vec::with_capacity(MAX_CURSOR_FRAMES),
            current: None,
            maximum_frames_seen: 0,
        };
        if let Some(root) = root {
            cursor.descend(root)?;
        }
        Ok(cursor)
    }

    fn push_frame(&mut self, frame: CursorFrame) -> Result<(), PersistentMapRejection> {
        if self.frames.len() >= MAX_CURSOR_FRAMES {
            return Err(PersistentMapRejection::CursorDepthExceeded);
        }
        self.frames.push(frame);
        self.maximum_frames_seen = self.maximum_frames_seen.max(self.frames.len());
        Ok(())
    }

    fn descend(&mut self, mut node: Arc<PersistentNode>) -> Result<(), PersistentMapRejection> {
        loop {
            match node.as_ref() {
                PersistentNode::Leaf(entry) => {
                    self.current = Some(entry.clone());
                    return Ok(());
                }
                PersistentNode::Collision(collision) => {
                    let first = collision
                        .entries
                        .first()
                        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
                        .clone();
                    self.push_frame(CursorFrame { node, next: 1 })?;
                    self.current = Some(first);
                    return Ok(());
                }
                PersistentNode::Branch(branch) => {
                    if branch.children.is_empty() {
                        return Err(PersistentMapRejection::InvalidFragmentProjection);
                    }
                    let first = branch.children[0].clone();
                    self.push_frame(CursorFrame { node, next: 1 })?;
                    node = first;
                }
            }
        }
    }

    fn current(&self) -> Option<(&PersistentRoot, &PersistentRoot)> {
        self.current
            .as_ref()
            .map(|entry| (&entry.key.root, &entry.value))
    }

    fn advance(&mut self) -> Result<bool, PersistentMapRejection> {
        self.current = None;
        loop {
            let Some(frame) = self.frames.pop() else {
                return Ok(false);
            };
            match frame.node.as_ref() {
                PersistentNode::Collision(collision) => {
                    if let Some(entry) = collision.entries.get(frame.next).cloned() {
                        self.push_frame(CursorFrame {
                            node: frame.node.clone(),
                            next: frame.next + 1,
                        })?;
                        self.current = Some(entry);
                        return Ok(true);
                    }
                }
                PersistentNode::Branch(branch) => {
                    if let Some(child) = branch.children.get(frame.next).cloned() {
                        self.push_frame(CursorFrame {
                            node: frame.node.clone(),
                            next: frame.next + 1,
                        })?;
                        self.descend(child)?;
                        return Ok(true);
                    }
                }
                PersistentNode::Leaf(_) => {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                }
            }
        }
    }

    fn retained_capacity_bytes(&self) -> usize {
        self.frames.capacity() * size_of::<CursorFrame>()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct PersistentMapObservation {
    entries: usize,
    node_allocations: usize,
    key_allocations: usize,
    entry_allocations: usize,
    child_slice_bytes: usize,
    collision_slice_bytes: usize,
    hamt_arc_edges: usize,
    vm_domain_arc_edges: usize,
    fragment_backing_arc_edges: usize,
    portable_atom_arc_edges: usize,
    maximum_path_depth: usize,
    maximum_collision_width: usize,
    inline_roots: usize,
    fragment_roots: usize,
    fragment_requested_bytes: u64,
    fragment_requested_allocations: u64,
    cursor_reserved_bytes: usize,
}

/// Closed external-lease result for one immutable persistent store.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct PersistentMapExternalLeaseObservation {
    pub(super) young_binary_words: usize,
    pub(super) old_binary_words: usize,
    pub(super) young_binary_leases: usize,
    pub(super) old_binary_leases: usize,
}

impl PersistentMapObservation {
    fn measure(store: &PersistentMapStore) -> Result<Self, PersistentMapRejection> {
        let mut report = Self {
            entries: store.len,
            vm_domain_arc_edges: 1,
            cursor_reserved_bytes: MAX_CURSOR_FRAMES
                .checked_mul(size_of::<CursorFrame>())
                .ok_or(PersistentMapRejection::CounterOverflow)?,
            ..Self::default()
        };
        let Some(root) = store.root.as_ref() else {
            return Ok(report);
        };
        let mut nodes = vec![(root.clone(), 0_usize)];
        let mut seen_nodes = HashSet::<*const PersistentNode>::new();
        let mut seen_entries = HashSet::<*const PersistentEntry>::new();
        let mut seen_keys = HashSet::<*const PersistentKey>::new();
        report.hamt_arc_edges = 1;

        while let Some((node, depth)) = nodes.pop() {
            if !seen_nodes.insert(Arc::as_ptr(&node)) {
                continue;
            }
            report.node_allocations = report
                .node_allocations
                .checked_add(1)
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            report.maximum_path_depth = report.maximum_path_depth.max(depth);
            match node.as_ref() {
                PersistentNode::Leaf(entry) => {
                    report.hamt_arc_edges = report
                        .hamt_arc_edges
                        .checked_add(1)
                        .ok_or(PersistentMapRejection::CounterOverflow)?;
                    report.measure_entry(entry, &mut seen_entries, &mut seen_keys)?;
                }
                PersistentNode::Branch(branch) => {
                    report.child_slice_bytes = report
                        .child_slice_bytes
                        .checked_add(
                            branch
                                .children
                                .len()
                                .checked_mul(size_of::<Arc<PersistentNode>>())
                                .ok_or(PersistentMapRejection::CounterOverflow)?,
                        )
                        .ok_or(PersistentMapRejection::CounterOverflow)?;
                    report.hamt_arc_edges = report
                        .hamt_arc_edges
                        .checked_add(branch.children.len())
                        .ok_or(PersistentMapRejection::CounterOverflow)?;
                    for child in branch.children.iter().rev() {
                        nodes.push((child.clone(), depth + 1));
                    }
                }
                PersistentNode::Collision(collision) => {
                    report.maximum_collision_width =
                        report.maximum_collision_width.max(collision.entries.len());
                    report.collision_slice_bytes = report
                        .collision_slice_bytes
                        .checked_add(
                            collision
                                .entries
                                .len()
                                .checked_mul(size_of::<Arc<PersistentEntry>>())
                                .ok_or(PersistentMapRejection::CounterOverflow)?,
                        )
                        .ok_or(PersistentMapRejection::CounterOverflow)?;
                    report.hamt_arc_edges = report
                        .hamt_arc_edges
                        .checked_add(collision.entries.len())
                        .ok_or(PersistentMapRejection::CounterOverflow)?;
                    for entry in &collision.entries {
                        report.measure_entry(entry, &mut seen_entries, &mut seen_keys)?;
                    }
                }
            }
        }
        Ok(report)
    }

    fn measure_entry(
        &mut self,
        entry: &Arc<PersistentEntry>,
        seen_entries: &mut HashSet<*const PersistentEntry>,
        seen_keys: &mut HashSet<*const PersistentKey>,
    ) -> Result<(), PersistentMapRejection> {
        if seen_entries.insert(Arc::as_ptr(entry)) {
            self.entry_allocations = self
                .entry_allocations
                .checked_add(1)
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            self.hamt_arc_edges = self
                .hamt_arc_edges
                .checked_add(1)
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            if seen_keys.insert(Arc::as_ptr(&entry.key)) {
                self.key_allocations = self
                    .key_allocations
                    .checked_add(1)
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
                self.measure_root(&entry.key.root)?;
            }
            self.measure_root(&entry.value)?;
        }
        Ok(())
    }

    fn measure_root(&mut self, root: &PersistentRoot) -> Result<(), PersistentMapRejection> {
        if root.as_inline().is_some() {
            self.inline_roots = self
                .inline_roots
                .checked_add(1)
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            if root
                .as_inline()
                .is_some_and(|immediate| immediate.as_atom().is_some())
            {
                self.portable_atom_arc_edges = self
                    .portable_atom_arc_edges
                    .checked_add(1)
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
            }
        } else {
            self.fragment_roots = self
                .fragment_roots
                .checked_add(1)
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            self.fragment_backing_arc_edges = self
                .fragment_backing_arc_edges
                .checked_add(1)
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            self.fragment_requested_bytes = self
                .fragment_requested_bytes
                .checked_add(root.retained_fragment_requested_bytes())
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            self.fragment_requested_allocations = self
                .fragment_requested_allocations
                .checked_add(root.retained_fragment_requested_allocations())
                .ok_or(PersistentMapRejection::CounterOverflow)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use core::mem::{align_of, size_of};
    use std::sync::{Arc, Weak};

    use erly_symbols::Atom;
    use proptest::prelude::*;

    use crate::external_manifest::{ExternalManifestDomain, ExternalManifestVmOwner};
    use crate::{ReprView, Term};

    use super::super::structural_fragment::cyclic_tuple_fragment_test_projection;
    use super::super::{
        FragmentObjectShape, FragmentObjectStart, FragmentReferenceKind, FragmentRootLocation,
        FragmentRootShape, FragmentStorageWord, FragmentVmDomain, FragmentVmOwner, ObjectKind,
        SegmentId, StructuralFragmentSealRejection, StructuralFragmentSegment, WordCount,
        WordOffset, execution_word_proof,
    };
    use super::*;

    enum IndependentNode {
        Small(i64),
        BigInt(NumBigInt),
        Float(f64),
        Atom(Atom),
        Nil,
        Tuple(Vec<usize>),
        Cons([usize; 2]),
    }

    /// Independent typed adapter for representation-neutral kernel evidence.
    ///
    /// This deliberately does not use Fragment words or PersistentRoot. It
    /// exercises the one shared equality/hash walker through a second source
    /// representation while the production legacy-Term and scoped-execution
    /// adapters remain open integration work.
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
                IndependentNode::BigInt(value) => Ok(SemanticValue::Scalar(
                    SemanticScalar::BigInt(CanonicalBigInt::new(value)?),
                )),
                IndependentNode::Float(value) => Ok(SemanticValue::Scalar(SemanticScalar::Float(
                    ExactFiniteFloat::new(*value)?,
                ))),
                IndependentNode::Atom(atom) => {
                    Ok(SemanticValue::Scalar(SemanticScalar::Atom(atom.as_str())))
                }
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

        fn object_shape(
            &self,
            object: Self::Object,
        ) -> Result<FragmentObjectShape, PersistentMapRejection> {
            match self.nodes.get(object) {
                Some(IndependentNode::Tuple(_)) => Ok(FragmentObjectShape::Tuple),
                Some(IndependentNode::Cons(_)) => Ok(FragmentObjectShape::Cons),
                _ => Err(PersistentMapRejection::InvalidFragmentProjection),
            }
        }

        fn object_arity(&self, object: Self::Object) -> Result<usize, PersistentMapRejection> {
            match self.nodes.get(object) {
                Some(IndependentNode::Tuple(fields)) => Ok(fields.len()),
                Some(IndependentNode::Cons(_)) => Ok(2),
                _ => Err(PersistentMapRejection::InvalidFragmentProjection),
            }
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

    #[derive(Clone, Copy)]
    struct BorrowedTermObject<'term>(&'term Term);

    impl PartialEq for BorrowedTermObject<'_> {
        fn eq(&self, other: &Self) -> bool {
            core::ptr::eq(self.0, other.0)
        }
    }

    impl Eq for BorrowedTermObject<'_> {}

    impl Hash for BorrowedTermObject<'_> {
        fn hash<H: Hasher>(&self, state: &mut H) {
            core::ptr::from_ref(self.0).hash(state);
        }
    }

    /// Test-only allocation-free adapter over the current owning Term.
    ///
    /// Borrowed object identity is used only for traversal memoization. Exact
    /// equality still comes from the shared scalar/shape/field walker.
    struct CurrentTermSemanticSource<'term> {
        root: &'term Term,
    }

    impl<'term> CurrentTermSemanticSource<'term> {
        fn value(
            &self,
            term: &'term Term,
        ) -> Result<SemanticValue<'term, BorrowedTermObject<'term>>, PersistentMapRejection>
        {
            match term.view() {
                ReprView::Int(value) => Ok(SemanticValue::Scalar(SemanticScalar::Small(
                    CanonicalSmall::new(value)?,
                ))),
                ReprView::BigInt(value) => Ok(SemanticValue::Scalar(SemanticScalar::BigInt(
                    CanonicalBigInt::new(value)?,
                ))),
                ReprView::Float(value) => Ok(SemanticValue::Scalar(SemanticScalar::Float(
                    ExactFiniteFloat::new(value)?,
                ))),
                ReprView::Atom(atom) => Ok(SemanticValue::Scalar(SemanticScalar::Atom(
                    atom.atom().as_str(),
                ))),
                ReprView::Nil => Ok(SemanticValue::Scalar(SemanticScalar::Nil)),
                ReprView::Tuple(_) | ReprView::Cons(_, _) => {
                    Ok(SemanticValue::Object(BorrowedTermObject(term)))
                }
                ReprView::Ref(_)
                | ReprView::Fun(_)
                | ReprView::Port(_)
                | ReprView::Resource(_)
                | ReprView::Pid(_)
                | ReprView::Map(_)
                | ReprView::HamtMap(_)
                | ReprView::Binary(_)
                | ReprView::BitBinary(_)
                | ReprView::NonValue
                | ReprView::MatchContext(_)
                | ReprView::NativeRecord(_) => {
                    Err(PersistentMapRejection::InvalidFragmentProjection)
                }
            }
        }
    }

    impl<'term> ExactMapKeySemanticSource for CurrentTermSemanticSource<'term> {
        type Object = BorrowedTermObject<'term>;

        fn root_value(&self) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
            self.value(self.root)
        }

        fn object_shape(
            &self,
            object: Self::Object,
        ) -> Result<FragmentObjectShape, PersistentMapRejection> {
            match object.0.view() {
                ReprView::Tuple(_) => Ok(FragmentObjectShape::Tuple),
                ReprView::Cons(_, _) => Ok(FragmentObjectShape::Cons),
                _ => Err(PersistentMapRejection::InvalidFragmentProjection),
            }
        }

        fn object_arity(&self, object: Self::Object) -> Result<usize, PersistentMapRejection> {
            match object.0.view() {
                ReprView::Tuple(fields) => Ok(fields.len()),
                ReprView::Cons(_, _) => Ok(2),
                _ => Err(PersistentMapRejection::InvalidFragmentProjection),
            }
        }

        fn object_field_value(
            &self,
            object: Self::Object,
            index: usize,
        ) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
            let field = match object.0.view() {
                ReprView::Tuple(fields) => fields.get(index),
                ReprView::Cons(head, _) if index == 0 => Some(head),
                ReprView::Cons(_, tail) if index == 1 => Some(tail),
                _ => None,
            }
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
            self.value(field)
        }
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
            let (manifest_owner, manifest_domain) =
                ExternalManifestVmOwner::new(vm.clone()).unwrap();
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
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            let extent = WordCount::new(u64::try_from(words.len()).unwrap()).unwrap();
            let structural: StructuralFragmentSegment =
                proof.structural_fragment_segment(segment, extent, words, starts);
            let root: FragmentRootLocation =
                proof.fragment_root_location(root_shape, segment, WordOffset::new(0).unwrap());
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
                vec![proof.fragment_object_start(
                    WordOffset::new(0).unwrap(),
                    FragmentObjectShape::Tuple,
                )],
                FragmentRootShape::Boxed,
            )
        }

        fn boxed_float(&self, value: f64) -> (PersistentRoot, Weak<()>) {
            let proof = execution_word_proof();
            self.root(
                vec![
                    proof.fragment_header(ObjectKind::Float, 1).unwrap(),
                    proof.fragment_float_payload(value).unwrap(),
                ],
                vec![proof.fragment_object_start(
                    WordOffset::new(0).unwrap(),
                    FragmentObjectShape::Float,
                )],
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
                vec![proof.fragment_object_start(
                    WordOffset::new(0).unwrap(),
                    FragmentObjectShape::BigInt,
                )],
                FragmentRootShape::Boxed,
            )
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
                        .fragment_header(
                            ObjectKind::BigInt,
                            u64::try_from(limbs.len() + 1).unwrap(),
                        )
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
                proof
                    .fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Tuple),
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
                vec![proof.fragment_object_start(
                    WordOffset::new(0).unwrap(),
                    FragmentObjectShape::Tuple,
                )],
                FragmentRootShape::Boxed,
            )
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
                    proof.fragment_object_start(
                        WordOffset::new(0).unwrap(),
                        FragmentObjectShape::Cons,
                    ),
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
                proof
                    .fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Tuple),
                proof.fragment_object_start(WordOffset::new(3).unwrap(), FragmentObjectShape::Cons),
            ];
            if !shared {
                words.extend([proof.fragment_small(7).unwrap(), proof.fragment_nil()]);
                starts.push(
                    proof.fragment_object_start(
                        WordOffset::new(5).unwrap(),
                        FragmentObjectShape::Cons,
                    ),
                );
            }
            self.root(words, starts, FragmentRootShape::Boxed)
        }
    }

    fn small(value: i64) -> PersistentRoot {
        PersistentRoot::inline(PortableImmediate::small(value).unwrap())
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

    #[test]
    fn family_admission_is_exhaustive_and_closed() {
        let admitted: Vec<_> = PersistentMapTermFamily::ALL
            .into_iter()
            .map(persistent_map_family_admission)
            .collect();
        assert_eq!(
            admitted
                .iter()
                .filter(|admission| matches!(
                    admission,
                    PersistentMapFamilyAdmission::PortableImmediate
                ))
                .count(),
            3
        );
        assert_eq!(
            admitted
                .iter()
                .filter(|admission| matches!(
                    admission,
                    PersistentMapFamilyAdmission::FragmentScalar
                ))
                .count(),
            2
        );
        assert_eq!(
            admitted
                .iter()
                .filter(|admission| matches!(
                    admission,
                    PersistentMapFamilyAdmission::FragmentCompound
                ))
                .count(),
            2
        );
        assert_eq!(
            admitted
                .iter()
                .filter(|admission| matches!(admission, PersistentMapFamilyAdmission::Rejected(_)))
                .count(),
            13
        );
        assert_eq!(
            persistent_map_family_admission(PersistentMapTermFamily::BigInt),
            PersistentMapFamilyAdmission::FragmentScalar
        );
        assert_eq!(
            persistent_map_family_admission(PersistentMapTermFamily::Float),
            PersistentMapFamilyAdmission::FragmentScalar
        );
        let admitted_families: Vec<_> = PersistentMapTermFamily::ALL
            .into_iter()
            .filter(|family| {
                !matches!(
                    persistent_map_family_admission(*family),
                    PersistentMapFamilyAdmission::Rejected(_)
                )
            })
            .collect();
        assert_eq!(
            admitted_families,
            vec![
                PersistentMapTermFamily::Small,
                PersistentMapTermFamily::Atom,
                PersistentMapTermFamily::Nil,
                PersistentMapTermFamily::Cons,
                PersistentMapTermFamily::BigInt,
                PersistentMapTermFamily::Float,
                PersistentMapTermFamily::Tuple,
            ]
        );
        assert_eq!(
            persistent_map_family_admission(PersistentMapTermFamily::MagicRef),
            PersistentMapFamilyAdmission::Rejected(PersistentMapDeferredFamily::MagicManifest)
        );
        assert_eq!(
            persistent_map_family_admission(PersistentMapTermFamily::Fun),
            PersistentMapFamilyAdmission::Rejected(PersistentMapDeferredFamily::CallableLease)
        );
        assert_eq!(
            persistent_map_family_admission(PersistentMapTermFamily::Resource),
            PersistentMapFamilyAdmission::Rejected(PersistentMapDeferredFamily::ResourceManifest)
        );
        assert_eq!(
            persistent_map_family_admission(PersistentMapTermFamily::HamtMap),
            PersistentMapFamilyAdmission::Rejected(
                PersistentMapDeferredFamily::NestedMapSemanticKernel
            )
        );
        assert_eq!(
            persistent_map_family_admission(PersistentMapTermFamily::NativeRecord),
            PersistentMapFamilyAdmission::Rejected(
                PersistentMapDeferredFamily::NativeRecordSemanticKernel
            )
        );
        for family in [
            PersistentMapTermFamily::Binary,
            PersistentMapTermFamily::BitBinary,
        ] {
            assert_eq!(
                persistent_map_family_admission(family),
                PersistentMapFamilyAdmission::Rejected(
                    PersistentMapDeferredFamily::BinarySemanticKernel
                )
            );
        }
    }

    #[test]
    fn layouts_pin_compact_nodes_entries_and_cursor_state() {
        assert_eq!(size_of::<PersistentKey>(), 40);
        assert_eq!(size_of::<PersistentEntry>(), 40);
        assert_eq!(size_of::<PersistentNode>(), 32);
        assert_eq!(align_of::<PersistentNode>(), 8);
        assert_eq!(size_of::<CursorFrame>(), 16);
        assert_eq!(size_of::<PersistentMapCursor>(), 40);
        assert_eq!(size_of::<PersistentMapStore>(), 40);
    }

    #[test]
    fn immediate_put_lookup_replace_remove_and_old_versions_are_exact() {
        let vm = VmIdentityDomain::new();
        let empty = PersistentMapStore::new(vm.clone());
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
        let store = PersistentMapStore::from_pairs_last_wins(
            vm.clone(),
            vec![(small(1), small(10)), (small(1), small(20))],
        )
        .unwrap();
        assert_eq!(store.len(), 1);
        let found = store.scope(&vm).unwrap().get(&small(1)).unwrap().0.unwrap();
        assert_small(found.value(), 20);

        assert_eq!(
            PersistentMapStore::from_pairs_reject_duplicates(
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
    fn compound_semantics_ignore_fragment_identity_and_dag_topology() {
        let domains = TestDomains::new();
        let (shared, _) = domains.dag_tuple(true);
        let (duplicated, _) = domains.dag_tuple(false);
        let routing = RandomState::new();
        let (shared_hash, _) = semantic_hash(&routing, &shared).unwrap();
        let (duplicated_hash, _) = semantic_hash(&routing, &duplicated).unwrap();
        assert_eq!(shared_hash, duplicated_hash);
        assert!(semantic_equal(&shared, &duplicated).unwrap().0);

        let inserted = PersistentMapStore::new(domains.vm.clone())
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
    fn shared_semantic_kernel_matches_independent_typed_adapter() {
        let domains = TestDomains::new();
        let (fragment, _) = domains.dag_tuple(true);
        let persistent = PersistentRootSemanticSource::new(&fragment).unwrap();
        let oracle_shared = IndependentSemanticSource::dag_tuple(true);
        let oracle_duplicated = IndependentSemanticSource::dag_tuple(false);
        let routing = RandomState::new();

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
    fn shared_semantic_kernel_matches_current_term_on_admitted_families() {
        // Term's exact equality and map-key behavior are independently pinned
        // to OTP 29.0.5 by term_ordering_differential.rs,
        // term_ordering_property.rs, and map_sort_invariant.rs. This adapter
        // proves those admitted current-Term projections use the same kernel
        // as PersistentRoot without putting Term in the store.
        let domains = TestDomains::new();
        let (fragment, _) = domains.dag_tuple(true);
        let persistent = PersistentRootSemanticSource::new(&fragment).unwrap();
        let list = || Term::cons(Term::int(7), Term::nil());
        let term = Term::tuple(vec![list(), list()]);
        let term_source = CurrentTermSemanticSource { root: &term };
        let routing = RandomState::new();
        assert!(exact_semantic_equal(&persistent, &term_source).unwrap().0);
        assert_eq!(
            exact_semantic_hash(&routing, &persistent).unwrap().0,
            exact_semantic_hash(&routing, &term_source).unwrap().0
        );

        for (persistent_root, term) in [
            (small(9), Term::int(9)),
            (
                atom("term_adapter_atom"),
                Term::atom(Atom::known("term_adapter_atom")),
            ),
            (nil(), Term::nil()),
        ] {
            let persistent = PersistentRootSemanticSource::new(&persistent_root).unwrap();
            let term_source = CurrentTermSemanticSource { root: &term };
            assert!(exact_semantic_equal(&persistent, &term_source).unwrap().0);
            assert_eq!(
                exact_semantic_hash(&routing, &persistent).unwrap().0,
                exact_semantic_hash(&routing, &term_source).unwrap().0
            );
        }
    }

    /// Pinned OTP 29.0.5 uses raw float bits for exact equality and its private
    /// HAMT hash. `erts_internal:cmp_term/2` orders `-0.0` before `+0.0`, and
    /// a map retains both keys. Every integer sorts before every float in that
    /// exact order, while a numerically equal integer and float remain separate
    /// map keys. Independently rebuilt bignums collapse to one key.
    #[test]
    fn fragment_numeric_admission_matches_pinned_otp_29_0_5_map_vector() {
        let domains = TestDomains::new();
        let routing = RandomState::new();
        for value in [
            NumBigInt::from(1_u8) << 100_u32,
            -((NumBigInt::from(1_u8) << 100_u32) + NumBigInt::from(1_u8)),
        ] {
            let current = Term::bigint(value.clone());
            let current_source = CurrentTermSemanticSource { root: &current };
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
                exact_semantic_equal(&current_source, &independent)
                    .unwrap()
                    .0
            );
            assert!(
                exact_semantic_equal(&fragment_source, &independent)
                    .unwrap()
                    .0
            );
            assert!(exact_semantic_equal(&independent, &rebuilt).unwrap().0);
            assert_eq!(
                exact_semantic_hash(&routing, &current_source).unwrap().0,
                exact_semantic_hash(&routing, &independent).unwrap().0
            );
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
            let current = Term::float(value);
            let current_source = CurrentTermSemanticSource { root: &current };
            let independent = IndependentSemanticSource {
                nodes: vec![IndependentNode::Float(value)],
                root: 0,
            };
            let (fragment, _) = domains.boxed_float(value);
            let fragment_source = PersistentRootSemanticSource::new(&fragment).unwrap();
            assert!(
                exact_semantic_equal(&current_source, &independent)
                    .unwrap()
                    .0
            );
            assert!(
                exact_semantic_equal(&fragment_source, &independent)
                    .unwrap()
                    .0
            );
            assert_eq!(
                exact_semantic_hash(&routing, &current_source).unwrap().0,
                exact_semantic_hash(&routing, &independent).unwrap().0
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

        let big = NumBigInt::from(1_u8) << 100_u32;
        let current = Term::tuple(vec![Term::bigint(big.clone()), Term::float(-0.0)]);
        let current_source = CurrentTermSemanticSource { root: &current };
        let independent = IndependentSemanticSource {
            nodes: vec![
                IndependentNode::BigInt(big.clone()),
                IndependentNode::Float(-0.0),
                IndependentNode::Tuple(vec![0, 1]),
            ],
            root: 2,
        };
        assert!(
            exact_semantic_equal(&current_source, &independent)
                .unwrap()
                .0
        );
        assert_eq!(
            exact_semantic_hash(&routing, &current_source).unwrap().0,
            exact_semantic_hash(&routing, &independent).unwrap().0
        );

        let rebuilt_big: NumBigInt = big.to_string().parse().expect("canonical decimal bignum");
        let store = PersistentMapStore::from_pairs_last_wins(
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
        let routing = RandomState::new();
        assert!(semantic_equal(&shared, &duplicated).unwrap().0);
        assert_eq!(
            semantic_hash(&routing, &shared).unwrap().0,
            semantic_hash(&routing, &duplicated).unwrap().0
        );

        let current = Term::tuple(vec![
            Term::bigint(integer.clone()),
            Term::bigint(integer),
            Term::float(-0.0),
        ]);
        let current_source = CurrentTermSemanticSource { root: &current };
        for fragment in [&shared, &duplicated] {
            let fragment_source = PersistentRootSemanticSource::new(fragment).unwrap();
            assert!(
                exact_semantic_equal(&fragment_source, &current_source)
                    .unwrap()
                    .0
            );
            assert_eq!(
                exact_semantic_hash(&routing, &fragment_source).unwrap().0,
                exact_semantic_hash(&routing, &current_source).unwrap().0
            );
        }

        let store = PersistentMapStore::new(domains.vm.clone())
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
        let requires_box = 1_i64 << 60;
        let malformed_small = IndependentSemanticSource {
            nodes: vec![IndependentNode::Small(requires_box)],
            root: 0,
        };
        assert_eq!(
            exact_semantic_hash(&RandomState::new(), &malformed_small)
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
            exact_semantic_hash(&RandomState::new(), &malformed_bigint)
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
                exact_semantic_hash(&RandomState::new(), &independent)
                    .err()
                    .unwrap(),
                PersistentMapRejection::NonFiniteFloat
            );
            let current = Term::float(value);
            assert_eq!(
                exact_semantic_hash(
                    &RandomState::new(),
                    &CurrentTermSemanticSource { root: &current },
                )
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
        let routing = RandomState::new();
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
        // [1|2] remain distinct keys. Updating retains the original key and
        // replacing or removing a value does not change unrelated entries.
        let domains = TestDomains::new();
        let (tuple_first, tuple_first_probe) = domains.tuple_of_smalls(&[1, 2]);
        let (tuple_duplicate, tuple_duplicate_probe) = domains.tuple_of_smalls(&[1, 2]);
        let (proper, _) = domains.proper_list(&[1, 2]);
        let (improper, _) = domains.improper_list(1, 2);
        let (dag_shared, dag_shared_probe) = domains.dag_tuple(true);
        let (dag_duplicated, dag_duplicate_probe) = domains.dag_tuple(false);
        let store = PersistentMapStore::from_pairs_last_wins(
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
        assert!(tuple_first_probe.upgrade().is_some());
        assert!(tuple_duplicate_probe.upgrade().is_none());
        assert!(dag_shared_probe.upgrade().is_some());
        assert!(dag_duplicate_probe.upgrade().is_none());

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
        assert!(tuple_first_probe.upgrade().is_some());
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
        let empty = PersistentMapStore::new(domains.vm.clone());
        let (foreign_key, _) = foreign.tuple_of_smalls(&[1]);
        assert_eq!(
            empty
                .scope(&domains.vm)
                .unwrap()
                .put(foreign_key, small(1))
                .err()
                .unwrap(),
            PersistentMapRejection::ForeignFragmentRoot
        );
        assert_eq!(
            empty.scope(&foreign.vm).err().unwrap(),
            PersistentMapRejection::ForeignStoreScope
        );

        let (shared_key, _) = domains.tuple_of_smalls(&[2]);
        let retained = shared_key.clone();
        assert!(matches!(
            empty.scope(&domains.vm).unwrap().put(shared_key, small(1)),
            Err(PersistentMapRejection::SharedFragmentCohort { strong_count: 2 })
        ));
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
                exact_semantic_hash(&RandomState::new(), &source)
                    .err()
                    .unwrap(),
                PersistentMapRejection::CyclicFragmentGraph
            );
        }
        drop(backing);
        assert!(backing_weak.upgrade().is_none());
    }

    #[test]
    fn collision_probe_exact_compares_every_candidate() {
        let routing = RandomState::new();
        let query = small(2);
        let (hash, _) = semantic_hash(&routing, &query).unwrap();
        let entry = |key: PersistentRoot, value: i64| {
            Arc::new(PersistentEntry {
                key: Arc::new(PersistentKey { root: key, hash }),
                value: small(value),
            })
        };
        let root = Arc::new(PersistentNode::Collision(CollisionNode {
            hash,
            entries: vec![entry(small(1), 10), entry(small(2), 20)].into_boxed_slice(),
        }));
        let probed = probe(Some(&root), &query, hash).unwrap();
        assert!(matches!(
            probed.terminal,
            ProbeTerminal::Collision {
                match_index: Some(1),
                ..
            }
        ));
        assert_eq!(probed.work.exact_comparisons, 2);
        assert!(probed.work.equality_stack_peak_len >= 1);
        assert!(probed.work.scratch_peak_known_payload_bytes > 0);
        assert!(probed.work.hash_table_bucket_layout_unavailable);
        assert!(probed.work.allocator_header_bytes_unavailable);
    }

    #[test]
    fn semantic_scratch_reports_deep_and_dag_capacity_without_rss_claims() {
        let domains = TestDomains::new();
        let values: Vec<i64> = (0..2_048).collect();
        let (deep_left, _) = domains.proper_list(&values);
        let (deep_right, _) = domains.proper_list(&values);
        let routing = RandomState::new();
        let (_, hash_work) = semantic_hash(&routing, &deep_left).unwrap();
        assert_eq!(hash_work.object_visits, 2_048);
        assert!(hash_work.task_peak_len >= 2_048);
        assert!(hash_work.memo_peak_len >= 2_048);
        assert!(hash_work.task_capacity >= hash_work.task_peak_len);
        assert!(hash_work.memo_capacity >= hash_work.memo_peak_len);
        assert!(hash_work.scratch_peak_known_payload_bytes > 0);
        assert!(hash_work.hash_table_bucket_layout_unavailable);
        assert!(hash_work.allocator_header_bytes_unavailable);

        let (equal, equality_work) = semantic_equal(&deep_left, &deep_right).unwrap();
        assert!(equal);
        assert!(equality_work.equality_seen_peak_len >= 2_048);
        assert!(equality_work.equality_seen_capacity >= equality_work.equality_seen_peak_len);
        assert!(equality_work.scratch_peak_known_payload_bytes > 0);

        let (dag, _) = domains.dag_tuple(true);
        let (_, dag_work) = semantic_hash(&routing, &dag).unwrap();
        assert_eq!(dag_work.object_visits, 2);
        assert_eq!(dag_work.field_visits, 4);
        assert!(dag_work.memo_peak_len >= 2);
    }

    #[test]
    fn cursor_retains_only_a_bounded_path_and_visits_every_entry_once() {
        let vm = VmIdentityDomain::new();
        let pairs = (0..256).map(|value| (small(value), small(value * 10)));
        let store = PersistentMapStore::from_pairs_last_wins(vm, pairs).unwrap();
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
        assert!(cursor.maximum_frames_seen <= MAX_CURSOR_FRAMES);
        assert_eq!(
            cursor.retained_capacity_bytes(),
            MAX_CURSOR_FRAMES * size_of::<CursorFrame>()
        );
        let observation = store.observe().unwrap();
        assert_eq!(observation.entries, 256);
        assert_eq!(observation.key_allocations, 256);
        assert_eq!(observation.entry_allocations, 256);
        assert!(observation.maximum_path_depth < HAMT_LEVELS);
    }

    #[test]
    fn replacement_and_removal_retire_only_unreferenced_value_cohorts() {
        let domains = TestDomains::new();
        let (old_value, old_probe) = domains.tuple_of_smalls(&[10]);
        let first = PersistentMapStore::new(domains.vm.clone())
            .scope(&domains.vm)
            .unwrap()
            .put(small(1), old_value)
            .unwrap()
            .store;
        let first_observation = first.observe().unwrap();
        assert_eq!(first_observation.vm_domain_arc_edges, 1);
        assert_eq!(first_observation.fragment_backing_arc_edges, 1);
        assert_eq!(first_observation.portable_atom_arc_edges, 0);
        assert!(first_observation.hamt_arc_edges >= 3);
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
        let store = PersistentMapStore::new(domains.vm.clone())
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
        for fault in [
            PersistentMapFault::AfterSemanticValidation,
            PersistentMapFault::AfterEntryConstruction,
            PersistentMapFault::BeforePublication,
        ] {
            let store = PersistentMapStore::new(domains.vm.clone());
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
                PersistentMapRejection::FaultInjected(fault)
            );
            assert!(store.is_empty());
            assert!(key_probe.upgrade().is_none());
            assert!(value_probe.upgrade().is_none());
        }

        let base = PersistentMapStore::from_pairs_last_wins(
            domains.vm.clone(),
            vec![(small(1), small(10)), (small(2), small(20))],
        )
        .unwrap();
        let (replacement, replacement_probe) = domains.tuple_of_smalls(&[30]);
        arm_fault(PersistentMapFault::RebuildLevel(0));
        assert_eq!(
            base.scope(&domains.vm)
                .unwrap()
                .put(small(1), replacement)
                .err()
                .unwrap(),
            PersistentMapRejection::FaultInjected(PersistentMapFault::RebuildLevel(0))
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

        arm_fault(PersistentMapFault::RebuildLevel(0));
        assert_eq!(
            base.scope(&domains.vm)
                .unwrap()
                .remove(&small(2))
                .err()
                .unwrap(),
            PersistentMapRejection::FaultInjected(PersistentMapFault::RebuildLevel(0))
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
        fn property_last_wins_matches_btree_model(
            pairs in prop::collection::vec((-1000_i64..1000, -1000_i64..1000), 0..200)
        ) {
            let vm = VmIdentityDomain::new();
            let store = PersistentMapStore::from_pairs_last_wins(
                vm.clone(),
                pairs.iter().map(|(key, value)| (small(*key), small(*value))),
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
            let routing = RandomState::new();
            prop_assert!(semantic_equal(&stored_key, &query_key).unwrap().0);
            prop_assert_eq!(
                semantic_hash(&routing, &stored_key).unwrap().0,
                semantic_hash(&routing, &query_key).unwrap().0
            );
            let store = PersistentMapStore::new(domains.vm.clone())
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
        fn property_boxed_numeric_semantics_match_current_term(
            integer in any::<i64>().prop_filter(
                "integer must require the boxed i61 form",
                |value| !(-(1_i64 << 60)..=((1_i64 << 60) - 1)).contains(value),
            ),
            float_bits in any::<u64>().prop_filter(
                "float must be a valid finite BEAM value",
                |bits| f64::from_bits(*bits).is_finite(),
            ),
        ) {
            let domains = TestDomains::new();
            let routing = RandomState::new();
            let big = NumBigInt::from(integer);
            let current_big = Term::bigint(big.clone());
            let current_big_source = CurrentTermSemanticSource { root: &current_big };
            let independent_big = IndependentSemanticSource {
                nodes: vec![IndependentNode::BigInt(big.clone())],
                root: 0,
            };
            let (fragment_big, _) = domains.boxed_bigint(&big);
            let fragment_big_source =
                PersistentRootSemanticSource::new(&fragment_big).unwrap();
            prop_assert!(
                exact_semantic_equal(&current_big_source, &independent_big)
                    .unwrap()
                    .0
            );
            prop_assert!(
                exact_semantic_equal(&fragment_big_source, &independent_big)
                    .unwrap()
                    .0
            );
            prop_assert_eq!(
                exact_semantic_hash(&routing, &current_big_source).unwrap().0,
                exact_semantic_hash(&routing, &independent_big).unwrap().0
            );
            prop_assert_eq!(
                exact_semantic_hash(&routing, &fragment_big_source).unwrap().0,
                exact_semantic_hash(&routing, &independent_big).unwrap().0
            );

            let float = f64::from_bits(float_bits);
            let current_float = Term::float(float);
            let current_float_source = CurrentTermSemanticSource { root: &current_float };
            let independent_float = IndependentSemanticSource {
                nodes: vec![IndependentNode::Float(float)],
                root: 0,
            };
            let (fragment_float, _) = domains.boxed_float(float);
            let fragment_float_source =
                PersistentRootSemanticSource::new(&fragment_float).unwrap();
            prop_assert!(
                exact_semantic_equal(&current_float_source, &independent_float)
                    .unwrap()
                    .0
            );
            prop_assert!(
                exact_semantic_equal(&fragment_float_source, &independent_float)
                    .unwrap()
                    .0
            );
            prop_assert_eq!(
                exact_semantic_hash(&routing, &current_float_source).unwrap().0,
                exact_semantic_hash(&routing, &independent_float).unwrap().0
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
        let first = PersistentMapStore::new(domains.vm.clone())
            .scope(&domains.vm)
            .unwrap()
            .put(key, value)
            .unwrap()
            .store;
        let observation = first.observe().unwrap();
        assert_eq!(observation.fragment_backing_arc_edges, 2);
        let clone = first.clone();
        let (replacement, replacement_probe) = domains.improper_list(4, 5);
        arm_fault(PersistentMapFault::BeforePublication);
        assert!(matches!(
            first.scope(&domains.vm).unwrap().put(small(9), replacement),
            Err(PersistentMapRejection::FaultInjected(
                PersistentMapFault::BeforePublication
            ))
        ));
        assert!(replacement_probe.upgrade().is_none());
        drop(first);
        assert!(key_probe.upgrade().is_some());
        assert!(value_probe.upgrade().is_some());
        drop(clone);
        assert!(key_probe.upgrade().is_none());
        assert!(value_probe.upgrade().is_none());
    }

    #[test]
    fn persistent_map_numeric_fragment_miri_faults_and_final_retirement_are_exact() {
        let domains = TestDomains::new();
        let integer = (NumBigInt::from(1_u8) << 100_u32) + NumBigInt::from(3_u8);
        for fault in [
            PersistentMapFault::AfterSemanticValidation,
            PersistentMapFault::AfterEntryConstruction,
            PersistentMapFault::BeforePublication,
        ] {
            let store = PersistentMapStore::new(domains.vm.clone());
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
                PersistentMapRejection::FaultInjected(fault)
            );
            assert!(store.is_empty());
            assert!(key_probe.upgrade().is_none());
            assert!(value_probe.upgrade().is_none());
        }

        let base = PersistentMapStore::from_pairs_last_wins(
            domains.vm.clone(),
            vec![(small(1), small(10)), (small(2), small(20))],
        )
        .unwrap();
        let (replacement, replacement_probe) = domains.boxed_bigint(&integer);
        arm_fault(PersistentMapFault::RebuildLevel(0));
        assert_eq!(
            base.scope(&domains.vm)
                .unwrap()
                .put(small(1), replacement)
                .err()
                .unwrap(),
            PersistentMapRejection::FaultInjected(PersistentMapFault::RebuildLevel(0))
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
        let first = PersistentMapStore::new(domains.vm.clone())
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
}
