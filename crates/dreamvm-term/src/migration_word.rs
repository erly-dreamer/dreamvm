//! Exact future word encoding for the selected term and heap migration.
//!
//! This module is available only under `term-heap-kernel-migration`. It fixes
//! one representation contract without changing the current [`crate::Term`]
//! constructors, projections, ownership, or collector paths. Decoding a
//! direct word yields an address candidate only. A heap owner must validate
//! that candidate against its live allocation and recover provenance from the
//! allocation's own pointer before any dereference.

use core::mem::{align_of, size_of};
use core::ptr::NonNull;

use crate::legacy_family_bridge::MigrationTermFamily;

const TAG_BITS: u32 = 3;
const TAG_MASK: u64 = 0b111;
const WORD_BYTES: u64 = 8;

const SPECIAL_NIL: u64 = 0;
const SPECIAL_NON_VALUE: u64 = 1;

const ATOM_INDEX_BITS: u32 = 24;
const MAX_ATOM_INDEX: u32 = (1_u32 << ATOM_INDEX_BITS) - 1;

const OWNER_SLOT_BITS: u32 = 28;
const OWNER_SLOT_SHIFT: u32 = TAG_BITS;
const OWNER_SLOT_MASK: u64 = (1_u64 << OWNER_SLOT_BITS) - 1;
const EXTERNAL_OFFSET_SHIFT: u32 = OWNER_SLOT_SHIFT + OWNER_SLOT_BITS;
const EXTERNAL_OFFSET_BITS: u32 = 64 - EXTERNAL_OFFSET_SHIFT;

const CONTROL_CLASS_SHIFT: u32 = TAG_BITS;
const CONTROL_CLASS_BITS: u32 = 3;
const CONTROL_CLASS_MASK: u64 = (1_u64 << CONTROL_CLASS_BITS) - 1;
const CONTROL_HEADER: u64 = 0;
const CONTROL_FORWARD: u64 = 1;
const CONTROL_UNINITIALIZED: u64 = 2;
const CONTROL_FREE: u64 = 3;

const HEADER_KIND_SHIFT: u32 = CONTROL_CLASS_SHIFT + CONTROL_CLASS_BITS;
const HEADER_KIND_BITS: u32 = 8;
const HEADER_KIND_MASK: u64 = (1_u64 << HEADER_KIND_BITS) - 1;
const HEADER_PAYLOAD_SHIFT: u32 = HEADER_KIND_SHIFT + HEADER_KIND_BITS;
const HEADER_PAYLOAD_BITS: u32 = 64 - HEADER_PAYLOAD_SHIFT;
const FORWARD_PAYLOAD_SHIFT: u32 = CONTROL_CLASS_SHIFT + CONTROL_CLASS_BITS;

const SMALL_MIN: i64 = -(1_i64 << 60);
const SMALL_MAX: i64 = (1_i64 << 60) - 1;

/// Largest one-based external owner slot carried by a migration word.
pub const MAX_MIGRATION_EXTERNAL_OWNER_SLOT: u32 = OWNER_SLOT_MASK as u32;
/// Largest word offset carried by an external migration word.
pub const MAX_MIGRATION_EXTERNAL_OFFSET_WORDS: u64 = (1_u64 << EXTERNAL_OFFSET_BITS) - 1;
/// Largest payload count carried by one flat object header.
pub const MAX_MIGRATION_HEADER_PAYLOAD_WORDS: u64 = (1_u64 << HEADER_PAYLOAD_BITS) - 1;

const MAX_MIGRATION_PROCESS_HEAP_WORDS: u64 = 1_u64 << HEADER_PAYLOAD_BITS;
const MAX_MIGRATION_FORWARD_OFFSET_WORDS: u64 = MAX_MIGRATION_PROCESS_HEAP_WORDS - 1;

#[cfg(test)]
pub(crate) const PRIMARY_DESIGN_ANCHOR: &str = "migration-word-primary-v1: 000=direct-boxed,001=direct-cons,010=i61,011=atom24,100=external-boxed,101=external-cons,110=special,111=heap-control";
#[cfg(test)]
pub(crate) const EXTERNAL_DESIGN_ANCHOR: &str =
    "migration-word-external-v1: owner-slot=28,word-offset=33,generation=scope-u64";
#[cfg(test)]
pub(crate) const HEADER_DESIGN_ANCHOR: &str =
    "migration-word-header-v1: control=3,kind=8,payload-words=50";
#[cfg(test)]
pub(crate) const KIND_DESIGN_ANCHOR: &str = "migration-word-kinds-v1: future=01:tuple,02:float,03:big-int,04:ref,05:magic-ref,06:fun,07:port,08:resource,09:pid,0a:flat-map,0b:hamt-map,0c:binary,0d:bit-binary,0e:match-context,0f:native-record; legacy=80:cons,81:big-int,82:float,83:ref,84:magic-ref,85:fun,86:port,87:resource,88:pid,89:tuple,8a:flat-map,8b:hamt-map,8c:binary,8d:bit-binary,8e:match-context,8f:native-record";

/// Primary three-bit class of the selected migration word.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum MigrationPrimaryTag {
    /// Direct address of a process-local headered object.
    DirectBoxed = 0b000,
    /// Direct address of a process-local cons cell.
    DirectCons = 0b001,
    /// Signed small integer in the remaining 61 bits.
    Small = 0b010,
    /// Canonical 24-bit atom registry index.
    Atom = 0b011,
    /// Owner-slot-relative headered object.
    ExternalBoxed = 0b100,
    /// Owner-slot-relative cons cell.
    ExternalCons = 0b101,
    /// Nil or the interpreter-private non-value sentinel.
    Special = 0b110,
    /// Heap-private header, forwarding, or allocator state.
    HeapControl = 0b111,
}

impl MigrationPrimaryTag {
    /// Every primary tag in exact bit order.
    pub const ALL: [Self; 8] = [
        Self::DirectBoxed,
        Self::DirectCons,
        Self::Small,
        Self::Atom,
        Self::ExternalBoxed,
        Self::ExternalCons,
        Self::Special,
        Self::HeapControl,
    ];

    /// Raw three-bit value.
    #[must_use]
    pub const fn bits(self) -> u64 {
        self as u64
    }
}

const _: () = {
    assert!(size_of::<u64>() == 8);
    assert!(size_of::<usize>() == 8);
    assert!(size_of::<*const ()>() == 8);
    assert!(align_of::<u64>() == 8);
    assert!(MigrationPrimaryTag::DirectBoxed.bits() == crate::tagged::TAG_BOXED);
    assert!(MigrationPrimaryTag::DirectCons.bits() == crate::tagged::TAG_CONS);
    assert!(MigrationPrimaryTag::Small.bits() == crate::tagged::TAG_SMALL);
    assert!(MigrationPrimaryTag::Atom.bits() == crate::tagged::TAG_ATOM);
    assert!(MigrationPrimaryTag::Special.bits() == crate::tagged::NIL_WORD & TAG_MASK);
    assert!(MigrationPrimaryTag::HeapControl.bits() == crate::tagged::TAG_MASK);
    assert!(SMALL_MIN == crate::tagged::SMALL_MIN);
    assert!(SMALL_MAX == crate::tagged::SMALL_MAX);
    assert!(MAX_MIGRATION_EXTERNAL_OWNER_SLOT == crate::external_manifest::MAX_EXTERNAL_OWNER_SLOT);
    assert!(MAX_MIGRATION_PROCESS_HEAP_WORDS == 1_u64 << 50);
    assert!(((1_u64 << 24) - 1 + 1) * WORD_BYTES < 64 * 1024 * 1024 * 1024);
};

/// Direct process-address shape.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MigrationDirectKind {
    /// Headered object.
    Boxed,
    /// Headerless two-word cons cell.
    Cons,
}

impl MigrationDirectKind {
    const fn tag(self) -> MigrationPrimaryTag {
        match self {
            Self::Boxed => MigrationPrimaryTag::DirectBoxed,
            Self::Cons => MigrationPrimaryTag::DirectCons,
        }
    }
}

/// External owner-relative shape.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MigrationExternalKind {
    /// Headered object.
    Boxed,
    /// Headerless two-word cons cell.
    Cons,
}

impl MigrationExternalKind {
    const fn tag(self) -> MigrationPrimaryTag {
        match self {
            Self::Boxed => MigrationPrimaryTag::ExternalBoxed,
            Self::Cons => MigrationPrimaryTag::ExternalCons,
        }
    }
}

/// Structurally decoded direct address candidate.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MigrationDirectReference {
    kind: MigrationDirectKind,
    address: u64,
}

impl MigrationDirectReference {
    /// Direct object shape.
    #[must_use]
    pub const fn kind(self) -> MigrationDirectKind {
        self.kind
    }

    /// Numeric address candidate.
    ///
    /// This value carries no provenance or lifetime authority.
    #[must_use]
    pub const fn address(self) -> u64 {
        self.address
    }
}

/// Structurally decoded external owner-relative reference.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MigrationExternalReference {
    kind: MigrationExternalKind,
    owner_slot: u32,
    word_offset: u64,
}

impl MigrationExternalReference {
    /// External object shape.
    #[must_use]
    pub const fn kind(self) -> MigrationExternalKind {
        self.kind
    }

    /// One-based owner slot.
    #[must_use]
    pub const fn owner_slot(self) -> u32 {
        self.owner_slot
    }

    /// Zero-based word offset within the owner.
    #[must_use]
    pub const fn word_offset(self) -> u64 {
        self.word_offset
    }
}

/// Structurally decoded execution word.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MigrationDecodedWord {
    /// Direct address candidate. An owner scope must validate it.
    Direct(MigrationDirectReference),
    /// Signed i61 immediate.
    Small(i64),
    /// Canonical atom registry index.
    Atom(u32),
    /// External owner-relative reference. A ticket must validate it.
    External(MigrationExternalReference),
    /// Empty list.
    Nil,
    /// Interpreter-private non-value sentinel.
    NonValue,
}

/// Exact 64-bit non-owning execution word selected for migration.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(transparent)]
pub struct MigrationWord(u64);

const _: () = {
    assert!(size_of::<MigrationWord>() == 8);
    assert!(align_of::<MigrationWord>() == 8);
};

impl MigrationWord {
    /// Encode a signed i61 immediate.
    ///
    /// # Errors
    ///
    /// Returns [`MigrationWordError::SmallOutOfRange`] when `value` requires a
    /// bignum object.
    pub fn small(value: i64) -> Result<Self, MigrationWordError> {
        if !(SMALL_MIN..=SMALL_MAX).contains(&value) {
            return Err(MigrationWordError::SmallOutOfRange(value));
        }
        Ok(Self(
            ((value as u64) << TAG_BITS) | MigrationPrimaryTag::Small.bits(),
        ))
    }

    /// Encode a canonical atom registry index.
    ///
    /// # Errors
    ///
    /// Returns [`MigrationWordError::AtomIndexOutOfRange`] above the 24-bit
    /// registry ceiling.
    pub fn atom(index: u32) -> Result<Self, MigrationWordError> {
        if index > MAX_ATOM_INDEX {
            return Err(MigrationWordError::AtomIndexOutOfRange(u64::from(index)));
        }
        Ok(Self(
            (u64::from(index) << TAG_BITS) | MigrationPrimaryTag::Atom.bits(),
        ))
    }

    /// Encode the empty list.
    #[must_use]
    pub const fn nil() -> Self {
        Self((SPECIAL_NIL << TAG_BITS) | MigrationPrimaryTag::Special.bits())
    }

    /// Encode the interpreter-private non-value sentinel.
    #[must_use]
    pub const fn non_value() -> Self {
        Self((SPECIAL_NON_VALUE << TAG_BITS) | MigrationPrimaryTag::Special.bits())
    }

    /// Encode a direct process address without exposing its provenance.
    ///
    /// The word is only an address token. A process owner must later recover a
    /// pointer from its own live allocation anchor.
    ///
    /// # Errors
    ///
    /// Rejects a null or non-eight-aligned pointer.
    pub fn direct<T>(
        pointer: NonNull<T>,
        kind: MigrationDirectKind,
    ) -> Result<Self, MigrationWordError> {
        let address = u64::try_from(pointer.as_ptr().addr())
            .map_err(|_| MigrationWordError::UnsupportedPointerWidth)?;
        Self::direct_address(address, kind)
    }

    fn direct_address(address: u64, kind: MigrationDirectKind) -> Result<Self, MigrationWordError> {
        if address == 0 {
            return Err(MigrationWordError::NullDirectAddress);
        }
        if address & TAG_MASK != 0 {
            return Err(MigrationWordError::UnalignedDirectAddress(address));
        }
        Ok(Self(address | kind.tag().bits()))
    }

    /// Encode an owner-slot-relative external reference.
    ///
    /// # Errors
    ///
    /// Rejects slot zero, a slot above the 28-bit ceiling, or an offset above
    /// the 33-bit ceiling.
    pub fn external(
        kind: MigrationExternalKind,
        owner_slot: u32,
        word_offset: u64,
    ) -> Result<Self, MigrationWordError> {
        if owner_slot == 0 {
            return Err(MigrationWordError::ZeroExternalOwnerSlot);
        }
        if owner_slot > MAX_MIGRATION_EXTERNAL_OWNER_SLOT {
            return Err(MigrationWordError::ExternalOwnerSlotOutOfRange(u64::from(
                owner_slot,
            )));
        }
        if word_offset > MAX_MIGRATION_EXTERNAL_OFFSET_WORDS {
            return Err(MigrationWordError::ExternalOffsetOutOfRange(word_offset));
        }
        Ok(Self(
            (word_offset << EXTERNAL_OFFSET_SHIFT)
                | (u64::from(owner_slot) << OWNER_SLOT_SHIFT)
                | kind.tag().bits(),
        ))
    }

    /// Validate and retain one arbitrary raw execution word.
    ///
    /// # Errors
    ///
    /// Returns the exact structural error for malformed, reserved, or
    /// heap-private encodings.
    pub fn from_raw(raw: u64) -> Result<Self, MigrationWordError> {
        let word = Self(raw);
        Self::decode_raw(raw)?;
        Ok(word)
    }

    /// Decode one arbitrary raw execution candidate without granting owner
    /// authority.
    ///
    /// # Errors
    ///
    /// Rejects malformed and heap-private bit patterns.
    pub fn decode_raw(raw: u64) -> Result<MigrationDecodedWord, MigrationWordError> {
        decode_execution_word(raw)
    }

    /// Raw 64-bit encoding.
    #[must_use]
    pub const fn raw(self) -> u64 {
        self.0
    }

    /// Decode structure without granting dereference or owner authority.
    ///
    /// # Errors
    ///
    /// Rejects malformed and heap-private bit patterns.
    pub fn decode(self) -> Result<MigrationDecodedWord, MigrationWordError> {
        Self::decode_raw(self.0)
    }

    /// Decode a BEAM-visible value.
    ///
    /// # Errors
    ///
    /// Rejects every malformed form and the interpreter-private non-value
    /// sentinel.
    pub fn decode_public(self) -> Result<MigrationDecodedWord, MigrationWordError> {
        match self.decode()? {
            MigrationDecodedWord::NonValue => Err(MigrationWordError::InternalNonValueEscaped),
            value => Ok(value),
        }
    }
}

fn decode_execution_word(raw: u64) -> Result<MigrationDecodedWord, MigrationWordError> {
    match raw & TAG_MASK {
        tag if tag == MigrationPrimaryTag::DirectBoxed.bits()
            || tag == MigrationPrimaryTag::DirectCons.bits() =>
        {
            let address = raw & !TAG_MASK;
            if address == 0 {
                return Err(MigrationWordError::NullDirectAddress);
            }
            let kind = if tag == MigrationPrimaryTag::DirectBoxed.bits() {
                MigrationDirectKind::Boxed
            } else {
                MigrationDirectKind::Cons
            };
            Ok(MigrationDecodedWord::Direct(MigrationDirectReference {
                kind,
                address,
            }))
        }
        tag if tag == MigrationPrimaryTag::Small.bits() => {
            Ok(MigrationDecodedWord::Small((raw as i64) >> TAG_BITS))
        }
        tag if tag == MigrationPrimaryTag::Atom.bits() => {
            let index = raw >> TAG_BITS;
            if index > u64::from(MAX_ATOM_INDEX) {
                return Err(MigrationWordError::AtomIndexOutOfRange(index));
            }
            Ok(MigrationDecodedWord::Atom(index as u32))
        }
        tag if tag == MigrationPrimaryTag::ExternalBoxed.bits()
            || tag == MigrationPrimaryTag::ExternalCons.bits() =>
        {
            let owner_slot = (raw >> OWNER_SLOT_SHIFT) & OWNER_SLOT_MASK;
            if owner_slot == 0 {
                return Err(MigrationWordError::ZeroExternalOwnerSlot);
            }
            let kind = if tag == MigrationPrimaryTag::ExternalBoxed.bits() {
                MigrationExternalKind::Boxed
            } else {
                MigrationExternalKind::Cons
            };
            Ok(MigrationDecodedWord::External(MigrationExternalReference {
                kind,
                owner_slot: owner_slot as u32,
                word_offset: raw >> EXTERNAL_OFFSET_SHIFT,
            }))
        }
        tag if tag == MigrationPrimaryTag::Special.bits() => match raw {
            value if value == SelfWord::NIL => Ok(MigrationDecodedWord::Nil),
            value if value == SelfWord::NON_VALUE => Ok(MigrationDecodedWord::NonValue),
            _ => Err(MigrationWordError::UnknownSpecial(raw >> TAG_BITS)),
        },
        tag if tag == MigrationPrimaryTag::HeapControl.bits() => {
            Err(MigrationWordError::HeapControlEscaped)
        }
        _ => unreachable!("the three-bit primary table is exhaustive"),
    }
}

struct SelfWord;

impl SelfWord {
    const NIL: u64 = MigrationWord::nil().raw();
    const NON_VALUE: u64 = MigrationWord::non_value().raw();
}

/// Exact header kind for one future flat object or transitional owner.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum MigrationObjectKind {
    /// Flat tuple payload.
    Tuple = 0x01,
    /// Inline floating-point payload.
    Float = 0x02,
    /// Inline bignum digits.
    BigInt = 0x03,
    /// Canonical reference payload.
    Ref = 0x04,
    /// Reference shell with an external magic lease.
    MagicRef = 0x05,
    /// Closure shell and declared environment slots.
    Fun = 0x06,
    /// Canonical port payload.
    Port = 0x07,
    /// Resource shell with an external lease.
    Resource = 0x08,
    /// Canonical process identity payload.
    Pid = 0x09,
    /// Flat map payload.
    FlatMap = 0x0a,
    /// Explicit persistent-map descriptor.
    HamtMap = 0x0b,
    /// Binary shell with an external byte lease.
    Binary = 0x0c,
    /// Bitstring shell with an external byte lease.
    BitBinary = 0x0d,
    /// Unique or pinned match cursor.
    MatchContext = 0x0e,
    /// Native record shell and declared value slots.
    NativeRecord = 0x0f,
    /// Transitional owning cons descriptor.
    LegacyCons = 0x80,
    /// Transitional owning bignum descriptor.
    LegacyBigInt = 0x81,
    /// Transitional owning float descriptor.
    LegacyFloat = 0x82,
    /// Transitional owning reference descriptor.
    LegacyRef = 0x83,
    /// Transitional owning magic-reference descriptor.
    LegacyMagicRef = 0x84,
    /// Transitional owning closure descriptor.
    LegacyFun = 0x85,
    /// Transitional owning port descriptor.
    LegacyPort = 0x86,
    /// Transitional owning resource descriptor.
    LegacyResource = 0x87,
    /// Transitional owning process identity descriptor.
    LegacyPid = 0x88,
    /// Transitional owning tuple descriptor.
    LegacyTuple = 0x89,
    /// Transitional owning flat-map descriptor.
    LegacyFlatMap = 0x8a,
    /// Detached-only transitional HAMT descriptor.
    LegacyHamtMap = 0x8b,
    /// Transitional owning binary descriptor.
    LegacyBinary = 0x8c,
    /// Transitional owning bitstring descriptor.
    LegacyBitBinary = 0x8d,
    /// Transitional owning match-context descriptor.
    LegacyMatchContext = 0x8e,
    /// Transitional owning native-record descriptor.
    LegacyNativeRecord = 0x8f,
}

impl MigrationObjectKind {
    /// Every admitted kind in exact code order.
    pub const ALL: [Self; 31] = [
        Self::Tuple,
        Self::Float,
        Self::BigInt,
        Self::Ref,
        Self::MagicRef,
        Self::Fun,
        Self::Port,
        Self::Resource,
        Self::Pid,
        Self::FlatMap,
        Self::HamtMap,
        Self::Binary,
        Self::BitBinary,
        Self::MatchContext,
        Self::NativeRecord,
        Self::LegacyCons,
        Self::LegacyBigInt,
        Self::LegacyFloat,
        Self::LegacyRef,
        Self::LegacyMagicRef,
        Self::LegacyFun,
        Self::LegacyPort,
        Self::LegacyResource,
        Self::LegacyPid,
        Self::LegacyTuple,
        Self::LegacyFlatMap,
        Self::LegacyHamtMap,
        Self::LegacyBinary,
        Self::LegacyBitBinary,
        Self::LegacyMatchContext,
        Self::LegacyNativeRecord,
    ];

    /// Exact eight-bit header code.
    #[must_use]
    pub const fn code(self) -> u8 {
        self as u8
    }

    /// Transitional family represented by this kind, when applicable.
    #[must_use]
    pub const fn legacy_family(self) -> Option<MigrationTermFamily> {
        match self {
            Self::LegacyCons => Some(MigrationTermFamily::Cons),
            Self::LegacyBigInt => Some(MigrationTermFamily::BigInt),
            Self::LegacyFloat => Some(MigrationTermFamily::Float),
            Self::LegacyRef => Some(MigrationTermFamily::Ref),
            Self::LegacyMagicRef => Some(MigrationTermFamily::MagicRef),
            Self::LegacyFun => Some(MigrationTermFamily::Fun),
            Self::LegacyPort => Some(MigrationTermFamily::Port),
            Self::LegacyResource => Some(MigrationTermFamily::Resource),
            Self::LegacyPid => Some(MigrationTermFamily::Pid),
            Self::LegacyTuple => Some(MigrationTermFamily::Tuple),
            Self::LegacyFlatMap => Some(MigrationTermFamily::FlatMap),
            Self::LegacyHamtMap => Some(MigrationTermFamily::HamtMap),
            Self::LegacyBinary => Some(MigrationTermFamily::Binary),
            Self::LegacyBitBinary => Some(MigrationTermFamily::BitBinary),
            Self::LegacyMatchContext => Some(MigrationTermFamily::MatchContext),
            Self::LegacyNativeRecord => Some(MigrationTermFamily::NativeRecord),
            Self::Tuple
            | Self::Float
            | Self::BigInt
            | Self::Ref
            | Self::MagicRef
            | Self::Fun
            | Self::Port
            | Self::Resource
            | Self::Pid
            | Self::FlatMap
            | Self::HamtMap
            | Self::Binary
            | Self::BitBinary
            | Self::MatchContext
            | Self::NativeRecord => None,
        }
    }

    /// Exact transitional descriptor kind for one legacy family.
    ///
    /// # Errors
    ///
    /// Immediates own no descriptor.
    pub const fn for_legacy_family(
        family: MigrationTermFamily,
    ) -> Result<Self, MigrationWordError> {
        match family {
            MigrationTermFamily::Immediate => Err(MigrationWordError::ImmediateHasNoDescriptor),
            MigrationTermFamily::Cons => Ok(Self::LegacyCons),
            MigrationTermFamily::BigInt => Ok(Self::LegacyBigInt),
            MigrationTermFamily::Float => Ok(Self::LegacyFloat),
            MigrationTermFamily::Ref => Ok(Self::LegacyRef),
            MigrationTermFamily::MagicRef => Ok(Self::LegacyMagicRef),
            MigrationTermFamily::Fun => Ok(Self::LegacyFun),
            MigrationTermFamily::Port => Ok(Self::LegacyPort),
            MigrationTermFamily::Resource => Ok(Self::LegacyResource),
            MigrationTermFamily::Pid => Ok(Self::LegacyPid),
            MigrationTermFamily::Tuple => Ok(Self::LegacyTuple),
            MigrationTermFamily::FlatMap => Ok(Self::LegacyFlatMap),
            MigrationTermFamily::HamtMap => Ok(Self::LegacyHamtMap),
            MigrationTermFamily::Binary => Ok(Self::LegacyBinary),
            MigrationTermFamily::BitBinary => Ok(Self::LegacyBitBinary),
            MigrationTermFamily::MatchContext => Ok(Self::LegacyMatchContext),
            MigrationTermFamily::NativeRecord => Ok(Self::LegacyNativeRecord),
        }
    }

    fn from_code(code: u64) -> Result<Self, MigrationWordError> {
        Self::ALL
            .into_iter()
            .find(|kind| u64::from(kind.code()) == code)
            .ok_or(MigrationWordError::UnknownObjectKind(code))
    }
}

/// Decoded flat object header.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MigrationObjectHeader {
    kind: MigrationObjectKind,
    payload_words: u64,
}

impl MigrationObjectHeader {
    fn new(kind: MigrationObjectKind, payload_words: u64) -> Result<Self, MigrationWordError> {
        if payload_words > MAX_MIGRATION_HEADER_PAYLOAD_WORDS {
            return Err(MigrationWordError::HeaderPayloadOutOfRange(payload_words));
        }
        if kind.legacy_family().is_some() && payload_words != 1 {
            return Err(MigrationWordError::LegacyDescriptorPayloadWords(
                payload_words,
            ));
        }
        Ok(Self {
            kind,
            payload_words,
        })
    }

    /// Header kind.
    #[must_use]
    pub const fn kind(self) -> MigrationObjectKind {
        self.kind
    }

    /// Number of words after the header.
    #[must_use]
    pub const fn payload_words(self) -> u64 {
        self.payload_words
    }

    /// Total object words including the header.
    ///
    /// # Errors
    ///
    /// Rejects arithmetic overflow.
    pub fn total_words(self) -> Result<u64, MigrationWordError> {
        self.payload_words
            .checked_add(1)
            .ok_or(MigrationWordError::ArithmeticOverflow)
    }

    /// Total object bytes including the header.
    ///
    /// # Errors
    ///
    /// Rejects arithmetic overflow.
    pub fn total_bytes(self) -> Result<u64, MigrationWordError> {
        self.total_words()?
            .checked_mul(WORD_BYTES)
            .ok_or(MigrationWordError::ArithmeticOverflow)
    }

    /// Checked exclusive object end in owner-word coordinates.
    ///
    /// # Errors
    ///
    /// Rejects arithmetic overflow or an end beyond `owner_words`.
    pub fn checked_end_word(
        self,
        start_word: u64,
        owner_words: u64,
    ) -> Result<u64, MigrationWordError> {
        let end = start_word
            .checked_add(self.total_words()?)
            .ok_or(MigrationWordError::ArithmeticOverflow)?;
        if end > owner_words {
            return Err(MigrationWordError::ObjectOutsideOwner {
                start_word,
                object_words: self.total_words()?,
                owner_words,
            });
        }
        Ok(end)
    }
}

/// Heap-private control state.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MigrationHeapControl {
    /// Flat object header.
    Header(MigrationObjectHeader),
    /// To-space word offset while the process is stopped.
    Forwarding {
        /// Zero-based word offset within the current to-space owner.
        to_space_word_offset: u64,
    },
    /// Fresh storage not yet published as an object.
    Uninitialized,
    /// Allocator-owned free storage.
    Free,
}

/// Exact 64-bit heap storage word.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(transparent)]
pub struct MigrationHeapWord(u64);

const _: () = {
    assert!(size_of::<MigrationHeapWord>() == 8);
    assert!(align_of::<MigrationHeapWord>() == 8);
};

#[repr(transparent)]
struct OpaqueLegacyOwnerWord(u64);

#[repr(C)]
struct LegacyOwnerDescriptorLayout {
    header: MigrationHeapWord,
    owner: OpaqueLegacyOwnerWord,
}

const _: () = {
    assert!(size_of::<OpaqueLegacyOwnerWord>() == size_of::<crate::Term>());
    assert!(align_of::<OpaqueLegacyOwnerWord>() == align_of::<crate::Term>());
    assert!(size_of::<LegacyOwnerDescriptorLayout>() == 16);
    assert!(align_of::<LegacyOwnerDescriptorLayout>() == 8);
};

impl MigrationHeapWord {
    /// Retain one arbitrary raw heap word for structural classification.
    ///
    /// This grants no execution or owner authority. Callers must use
    /// [`Self::decode_control`] or [`Self::decode_execution`] before use.
    #[must_use]
    pub const fn from_raw(raw: u64) -> Self {
        Self(raw)
    }

    /// Store one execution word in a flat object field.
    #[must_use]
    pub const fn execution(word: MigrationWord) -> Self {
        Self(word.raw())
    }

    /// Encode one selected flat object header.
    ///
    /// # Errors
    ///
    /// Rejects an oversized payload or a legacy descriptor whose payload is
    /// not exactly one opaque owning-Term word.
    pub fn header(
        kind: MigrationObjectKind,
        payload_words: u64,
    ) -> Result<Self, MigrationWordError> {
        let header = MigrationObjectHeader::new(kind, payload_words)?;
        Ok(Self(
            (header.payload_words << HEADER_PAYLOAD_SHIFT)
                | (u64::from(header.kind.code()) << HEADER_KIND_SHIFT)
                | (CONTROL_HEADER << CONTROL_CLASS_SHIFT)
                | MigrationPrimaryTag::HeapControl.bits(),
        ))
    }

    /// Encode the exact two-word descriptor header for one legacy owner.
    ///
    /// # Errors
    ///
    /// Immediates own no descriptor.
    pub fn legacy_owner_header(family: MigrationTermFamily) -> Result<Self, MigrationWordError> {
        Self::header(MigrationObjectKind::for_legacy_family(family)?, 1)
    }

    /// Encode one collector-private forwarding offset.
    ///
    /// # Errors
    ///
    /// Rejects an offset outside the selected 50-bit process-heap ceiling.
    pub fn forwarding(to_space_word_offset: u64) -> Result<Self, MigrationWordError> {
        if to_space_word_offset > MAX_MIGRATION_FORWARD_OFFSET_WORDS {
            return Err(MigrationWordError::ForwardOffsetOutOfRange(
                to_space_word_offset,
            ));
        }
        Ok(Self(
            (to_space_word_offset << FORWARD_PAYLOAD_SHIFT)
                | (CONTROL_FORWARD << CONTROL_CLASS_SHIFT)
                | MigrationPrimaryTag::HeapControl.bits(),
        ))
    }

    /// Encode unpublished allocator storage.
    #[must_use]
    pub const fn uninitialized() -> Self {
        Self(
            (CONTROL_UNINITIALIZED << CONTROL_CLASS_SHIFT)
                | MigrationPrimaryTag::HeapControl.bits(),
        )
    }

    /// Encode allocator-owned free storage.
    #[must_use]
    pub const fn free() -> Self {
        Self((CONTROL_FREE << CONTROL_CLASS_SHIFT) | MigrationPrimaryTag::HeapControl.bits())
    }

    /// Raw 64-bit storage word.
    #[must_use]
    pub const fn raw(self) -> u64 {
        self.0
    }

    /// Decode one heap-private control word.
    ///
    /// # Errors
    ///
    /// Rejects execution values, unknown kinds, reserved classes, dirty
    /// allocator sentinels, and oversized forwarding offsets.
    pub fn decode_control(self) -> Result<MigrationHeapControl, MigrationWordError> {
        decode_heap_control(self.0)
    }

    /// Decode one flat field as an execution word.
    ///
    /// # Errors
    ///
    /// Rejects heap-control words and every malformed execution form.
    pub fn decode_execution(self) -> Result<MigrationWord, MigrationWordError> {
        MigrationWord::from_raw(self.0)
    }
}

fn decode_heap_control(raw: u64) -> Result<MigrationHeapControl, MigrationWordError> {
    if raw & TAG_MASK != MigrationPrimaryTag::HeapControl.bits() {
        return Err(MigrationWordError::NotHeapControl);
    }
    let class = (raw >> CONTROL_CLASS_SHIFT) & CONTROL_CLASS_MASK;
    match class {
        CONTROL_HEADER => {
            let kind_code = (raw >> HEADER_KIND_SHIFT) & HEADER_KIND_MASK;
            let header = MigrationObjectHeader::new(
                MigrationObjectKind::from_code(kind_code)?,
                raw >> HEADER_PAYLOAD_SHIFT,
            )?;
            Ok(MigrationHeapControl::Header(header))
        }
        CONTROL_FORWARD => {
            let offset = raw >> FORWARD_PAYLOAD_SHIFT;
            if offset > MAX_MIGRATION_FORWARD_OFFSET_WORDS {
                return Err(MigrationWordError::ForwardOffsetOutOfRange(offset));
            }
            Ok(MigrationHeapControl::Forwarding {
                to_space_word_offset: offset,
            })
        }
        CONTROL_UNINITIALIZED | CONTROL_FREE => {
            let payload = raw >> FORWARD_PAYLOAD_SHIFT;
            if payload != 0 {
                return Err(MigrationWordError::ReservedControlPayload { class, payload });
            }
            if class == CONTROL_UNINITIALIZED {
                Ok(MigrationHeapControl::Uninitialized)
            } else {
                Ok(MigrationHeapControl::Free)
            }
        }
        _ => Err(MigrationWordError::UnknownControlClass(class)),
    }
}

/// Structural encoding or bounds failure.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MigrationWordError {
    /// This target cannot represent one migration word in one pointer width.
    UnsupportedPointerWidth,
    /// A direct address was null.
    NullDirectAddress,
    /// A direct address did not preserve three low alignment bits.
    UnalignedDirectAddress(u64),
    /// Integer requires a bignum object.
    SmallOutOfRange(i64),
    /// Atom index used reserved upper payload bits.
    AtomIndexOutOfRange(u64),
    /// External owner slot zero is permanently invalid.
    ZeroExternalOwnerSlot,
    /// External owner slot exceeded its 28-bit field.
    ExternalOwnerSlotOutOfRange(u64),
    /// External word offset exceeded its 33-bit field.
    ExternalOffsetOutOfRange(u64),
    /// Special immediate code is reserved.
    UnknownSpecial(u64),
    /// Heap-private control state reached execution decoding.
    HeapControlEscaped,
    /// Interpreter-private non-value reached public decoding.
    InternalNonValueEscaped,
    /// Execution value reached heap-control decoding.
    NotHeapControl,
    /// Heap-control class is reserved.
    UnknownControlClass(u64),
    /// Header kind is zero or reserved.
    UnknownObjectKind(u64),
    /// Header payload exceeded 50 bits.
    HeaderPayloadOutOfRange(u64),
    /// A transitional descriptor did not contain exactly one owner word.
    LegacyDescriptorPayloadWords(u64),
    /// An immediate was requested as a legacy owner descriptor.
    ImmediateHasNoDescriptor,
    /// Forwarding offset exceeded the process-heap ceiling.
    ForwardOffsetOutOfRange(u64),
    /// Uninitialized or free control state carried nonzero payload.
    ReservedControlPayload {
        /// Control class.
        class: u64,
        /// Rejected nonzero payload.
        payload: u64,
    },
    /// Checked arithmetic overflowed.
    ArithmeticOverflow,
    /// A headered object exceeded its owning block.
    ObjectOutsideOwner {
        /// Header position in owner words.
        start_word: u64,
        /// Header plus payload words.
        object_words: u64,
        /// Complete owner capacity in words.
        owner_words: u64,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    use erly_symbols::Atom;
    use proptest::prelude::*;

    #[test]
    fn primary_table_is_exact_disjoint_and_pinned_to_current_term() {
        for (bits, tag) in MigrationPrimaryTag::ALL.into_iter().enumerate() {
            assert_eq!(u64::try_from(bits).unwrap(), tag.bits());
            assert_eq!(tag.bits() & !TAG_MASK, 0);
        }

        for value in [SMALL_MIN, -1, 0, 1, SMALL_MAX] {
            let current = crate::Term::int(value);
            assert_eq!(
                MigrationWord::small(value).unwrap().raw(),
                current.raw_word()
            );
        }
        assert_eq!(MigrationWord::nil().raw(), crate::Term::nil().raw_word());
        assert_eq!(
            MigrationWord::non_value().raw(),
            crate::Term::NON_VALUE.raw_word()
        );

        let current = crate::Term::atom(Atom::from_utf8(b"migration_word_contract").unwrap());
        let index = current.raw_word() >> TAG_BITS;
        assert_eq!(
            MigrationWord::atom(index as u32).unwrap().raw(),
            current.raw_word()
        );
    }

    #[test]
    fn selected_design_contains_the_machine_checked_contract_anchors() {
        let design = include_str!("../../../docs/design/term/term-heap-kernel-migration.md");
        for anchor in [
            PRIMARY_DESIGN_ANCHOR,
            EXTERNAL_DESIGN_ANCHOR,
            HEADER_DESIGN_ANCHOR,
            KIND_DESIGN_ANCHOR,
        ] {
            assert!(design.contains(anchor), "missing design anchor: {anchor}");
        }
    }

    #[test]
    fn every_current_owned_family_has_one_exact_legacy_descriptor_kind() {
        assert_eq!(
            MigrationObjectKind::for_legacy_family(MigrationTermFamily::Immediate),
            Err(MigrationWordError::ImmediateHasNoDescriptor)
        );
        let mut seen = Vec::new();
        for family in MigrationTermFamily::ALL {
            if family == MigrationTermFamily::Immediate {
                continue;
            }
            let kind = MigrationObjectKind::for_legacy_family(family).unwrap();
            assert_eq!(kind.legacy_family(), Some(family));
            assert!((0x80..=0x8f).contains(&kind.code()));
            seen.push(kind.code());
            let word = MigrationHeapWord::legacy_owner_header(family).unwrap();
            assert_eq!(
                word.decode_control().unwrap(),
                MigrationHeapControl::Header(MigrationObjectHeader {
                    kind,
                    payload_words: 1,
                })
            );
        }
        seen.sort_unstable();
        assert_eq!(seen, (0x80_u8..=0x8f).collect::<Vec<_>>());

        let all_codes = MigrationObjectKind::ALL
            .into_iter()
            .map(MigrationObjectKind::code)
            .collect::<Vec<_>>();
        let exact_codes = (0x01_u8..=0x0f).chain(0x80_u8..=0x8f).collect::<Vec<_>>();
        assert_eq!(all_codes, exact_codes);
    }

    #[test]
    fn immediate_and_structural_boundaries_are_canonical() {
        assert_eq!(
            MigrationWord::small(SMALL_MIN - 1),
            Err(MigrationWordError::SmallOutOfRange(SMALL_MIN - 1))
        );
        assert_eq!(
            MigrationWord::small(SMALL_MAX + 1),
            Err(MigrationWordError::SmallOutOfRange(SMALL_MAX + 1))
        );
        assert_eq!(
            MigrationWord::from_raw(
                ((u64::from(MAX_ATOM_INDEX) + 1) << TAG_BITS) | MigrationPrimaryTag::Atom.bits()
            ),
            Err(MigrationWordError::AtomIndexOutOfRange(
                u64::from(MAX_ATOM_INDEX) + 1
            ))
        );
        assert_eq!(
            MigrationWord::from_raw((2 << TAG_BITS) | MigrationPrimaryTag::Special.bits()),
            Err(MigrationWordError::UnknownSpecial(2))
        );
        assert_eq!(
            MigrationWord::non_value().decode_public(),
            Err(MigrationWordError::InternalNonValueEscaped)
        );
        assert_eq!(
            MigrationWord::from_raw(MigrationPrimaryTag::DirectBoxed.bits()),
            Err(MigrationWordError::NullDirectAddress)
        );
    }

    #[test]
    fn direct_encoding_retains_bit_48_and_every_higher_address_bit() {
        for address in [1_u64 << 48, (1_u64 << 57) | (1_u64 << 48), !TAG_MASK] {
            let word = MigrationWord::direct_address(address, MigrationDirectKind::Cons).unwrap();
            assert_eq!(
                word.decode().unwrap(),
                MigrationDecodedWord::Direct(MigrationDirectReference {
                    kind: MigrationDirectKind::Cons,
                    address,
                })
            );
        }
        assert_eq!(
            MigrationWord::direct_address(0x1001, MigrationDirectKind::Boxed),
            Err(MigrationWordError::UnalignedDirectAddress(0x1001))
        );
    }

    #[test]
    fn external_ranges_are_exact_and_realistic() {
        let word = MigrationWord::external(
            MigrationExternalKind::Boxed,
            MAX_MIGRATION_EXTERNAL_OWNER_SLOT,
            MAX_MIGRATION_EXTERNAL_OFFSET_WORDS,
        )
        .unwrap();
        assert_eq!(
            word.decode().unwrap(),
            MigrationDecodedWord::External(MigrationExternalReference {
                kind: MigrationExternalKind::Boxed,
                owner_slot: MAX_MIGRATION_EXTERNAL_OWNER_SLOT,
                word_offset: MAX_MIGRATION_EXTERNAL_OFFSET_WORDS,
            })
        );
        assert_eq!(
            (MAX_MIGRATION_EXTERNAL_OFFSET_WORDS + 1) * WORD_BYTES,
            64 * 1024 * 1024 * 1024
        );
        assert_eq!(
            u64::from(MAX_MIGRATION_EXTERNAL_OWNER_SLOT) * 16,
            4_294_967_280
        );
        assert_eq!(
            MigrationWord::external(MigrationExternalKind::Cons, 0, 0),
            Err(MigrationWordError::ZeroExternalOwnerSlot)
        );
        assert_eq!(
            MigrationWord::external(
                MigrationExternalKind::Cons,
                MAX_MIGRATION_EXTERNAL_OWNER_SLOT + 1,
                0,
            ),
            Err(MigrationWordError::ExternalOwnerSlotOutOfRange(
                u64::from(MAX_MIGRATION_EXTERNAL_OWNER_SLOT) + 1,
            ))
        );
        assert_eq!(
            MigrationWord::external(
                MigrationExternalKind::Cons,
                1,
                MAX_MIGRATION_EXTERNAL_OFFSET_WORDS + 1,
            ),
            Err(MigrationWordError::ExternalOffsetOutOfRange(
                MAX_MIGRATION_EXTERNAL_OFFSET_WORDS + 1,
            ))
        );
    }

    #[test]
    fn headers_forwarding_and_reserved_controls_are_exact() {
        let maximum = MigrationHeapWord::header(
            MigrationObjectKind::Tuple,
            MAX_MIGRATION_HEADER_PAYLOAD_WORDS,
        )
        .unwrap();
        let MigrationHeapControl::Header(header) = maximum.decode_control().unwrap() else {
            unreachable!();
        };
        assert_eq!(header.total_words().unwrap(), 1_u64 << 50);
        assert_eq!(header.total_bytes().unwrap(), 1_u64 << 53);
        assert_eq!(header.checked_end_word(0, 1_u64 << 50), Ok(1_u64 << 50));
        assert!(matches!(
            header.checked_end_word(1, 1_u64 << 50),
            Err(MigrationWordError::ObjectOutsideOwner { .. })
        ));
        assert_eq!(
            header.checked_end_word(u64::MAX, u64::MAX),
            Err(MigrationWordError::ArithmeticOverflow)
        );
        assert_eq!(
            MigrationHeapWord::header(
                MigrationObjectKind::Tuple,
                MAX_MIGRATION_HEADER_PAYLOAD_WORDS + 1,
            ),
            Err(MigrationWordError::HeaderPayloadOutOfRange(
                MAX_MIGRATION_HEADER_PAYLOAD_WORDS + 1,
            ))
        );
        assert_eq!(
            MigrationHeapWord::header(MigrationObjectKind::LegacyTuple, 2),
            Err(MigrationWordError::LegacyDescriptorPayloadWords(2))
        );

        assert_eq!(
            MigrationHeapWord::forwarding(MAX_MIGRATION_FORWARD_OFFSET_WORDS + 1),
            Err(MigrationWordError::ForwardOffsetOutOfRange(
                MAX_MIGRATION_FORWARD_OFFSET_WORDS + 1,
            ))
        );
        let noncanonical_forward = MigrationHeapWord(
            ((MAX_MIGRATION_FORWARD_OFFSET_WORDS + 1) << FORWARD_PAYLOAD_SHIFT)
                | (CONTROL_FORWARD << CONTROL_CLASS_SHIFT)
                | MigrationPrimaryTag::HeapControl.bits(),
        );
        assert_eq!(
            noncanonical_forward.decode_control(),
            Err(MigrationWordError::ForwardOffsetOutOfRange(
                MAX_MIGRATION_FORWARD_OFFSET_WORDS + 1,
            ))
        );

        let unknown = MigrationHeapWord(
            (0x10_u64 << HEADER_KIND_SHIFT) | MigrationPrimaryTag::HeapControl.bits(),
        );
        assert_eq!(
            unknown.decode_control(),
            Err(MigrationWordError::UnknownObjectKind(0x10))
        );

        for control in [
            MigrationHeapWord::header(MigrationObjectKind::Tuple, 0).unwrap(),
            MigrationHeapWord::forwarding(0).unwrap(),
            MigrationHeapWord::uninitialized(),
            MigrationHeapWord::free(),
        ] {
            assert_eq!(
                control.decode_execution(),
                Err(MigrationWordError::HeapControlEscaped)
            );
        }

        let dirty = MigrationHeapWord(
            (1_u64 << FORWARD_PAYLOAD_SHIFT)
                | (CONTROL_FREE << CONTROL_CLASS_SHIFT)
                | MigrationPrimaryTag::HeapControl.bits(),
        );
        assert_eq!(
            dirty.decode_control(),
            Err(MigrationWordError::ReservedControlPayload {
                class: CONTROL_FREE,
                payload: 1,
            })
        );
        for class in 4_u64..=7 {
            let reserved = MigrationHeapWord(
                (class << CONTROL_CLASS_SHIFT) | MigrationPrimaryTag::HeapControl.bits(),
            );
            assert_eq!(
                reserved.decode_control(),
                Err(MigrationWordError::UnknownControlClass(class))
            );
        }
    }

    #[test]
    fn every_header_kind_code_is_admitted_or_rejected_exhaustively() {
        for code in 0_u64..=u64::from(u8::MAX) {
            let selected = MigrationObjectKind::ALL
                .into_iter()
                .find(|kind| u64::from(kind.code()) == code);
            let payload = if selected.is_some_and(|kind| kind.legacy_family().is_some()) {
                1
            } else {
                0
            };
            let word = MigrationHeapWord(
                (payload << HEADER_PAYLOAD_SHIFT)
                    | (code << HEADER_KIND_SHIFT)
                    | MigrationPrimaryTag::HeapControl.bits(),
            );
            match selected {
                Some(kind) => assert_eq!(
                    word.decode_control(),
                    Ok(MigrationHeapControl::Header(MigrationObjectHeader {
                        kind,
                        payload_words: payload,
                    }))
                ),
                None => assert_eq!(
                    word.decode_control(),
                    Err(MigrationWordError::UnknownObjectKind(code))
                ),
            }
        }
    }

    proptest! {
        #[test]
        fn arbitrary_u64_classification_is_total(raw in any::<u64>()) {
            if raw & TAG_MASK == MigrationPrimaryTag::HeapControl.bits() {
                let result = MigrationHeapWord(raw).decode_control();
                if let Ok(control) = result {
                    let admitted = matches!(
                        control,
                        MigrationHeapControl::Header(_)
                            | MigrationHeapControl::Forwarding { .. }
                            | MigrationHeapControl::Uninitialized
                            | MigrationHeapControl::Free
                    );
                    prop_assert!(admitted);
                }
            } else {
                let result = MigrationWord::from_raw(raw);
                if let Ok(word) = result {
                    prop_assert_eq!(word.raw(), raw);
                    prop_assert!(word.decode().is_ok());
                }
            }
        }

        #[test]
        fn every_i61_round_trips(value in SMALL_MIN..=SMALL_MAX) {
            prop_assert_eq!(
                MigrationWord::small(value).unwrap().decode().unwrap(),
                MigrationDecodedWord::Small(value)
            );
        }

        #[test]
        fn every_atom_index_round_trips(index in 0_u32..=MAX_ATOM_INDEX) {
            prop_assert_eq!(
                MigrationWord::atom(index).unwrap().decode().unwrap(),
                MigrationDecodedWord::Atom(index)
            );
        }

        #[test]
        fn every_external_payload_round_trips(
            slot in 1_u32..=MAX_MIGRATION_EXTERNAL_OWNER_SLOT,
            offset in 0_u64..=MAX_MIGRATION_EXTERNAL_OFFSET_WORDS,
            cons in any::<bool>(),
        ) {
            let kind = if cons {
                MigrationExternalKind::Cons
            } else {
                MigrationExternalKind::Boxed
            };
            let word = MigrationWord::external(kind, slot, offset).unwrap();
            prop_assert_eq!(
                word.decode().unwrap(),
                MigrationDecodedWord::External(MigrationExternalReference {
                    kind,
                    owner_slot: slot,
                    word_offset: offset,
                })
            );
        }

        #[test]
        fn every_object_kind_and_header_size_round_trips(
            kind_index in 0_usize..MigrationObjectKind::ALL.len(),
            payload in 0_u64..=MAX_MIGRATION_HEADER_PAYLOAD_WORDS,
        ) {
            let kind = MigrationObjectKind::ALL[kind_index];
            let payload = if kind.legacy_family().is_some() { 1 } else { payload };
            let word = MigrationHeapWord::header(kind, payload).unwrap();
            prop_assert_eq!(
                word.decode_control().unwrap(),
                MigrationHeapControl::Header(MigrationObjectHeader {
                    kind,
                    payload_words: payload,
                })
            );
        }
    }
}
