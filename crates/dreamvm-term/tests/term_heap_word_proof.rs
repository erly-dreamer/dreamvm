//! Safe proof packet for the candidate non-owning term-heap word.
//!
//! This integration test is deliberately feature-gated and defines its own
//! private word types. It does not alter, wrap, or construct the production
//! `dreamvm_term::Term` representation.

#![cfg(feature = "term-heap-word-proof")]

use core::mem::{align_of, size_of};
use core::num::NonZeroU64;
use core::ptr::NonNull;
use std::collections::BTreeMap;

use proptest::prelude::*;

const TAG_BITS: u32 = 3;
const TAG_MASK: u64 = 0b111;
const TAG_PROCESS_BOXED: u64 = 0b000;
const TAG_PROCESS_CONS: u64 = 0b001;
const TAG_SMALL: u64 = 0b010;
const TAG_ATOM: u64 = 0b011;
const TAG_EXTERNAL_BOXED: u64 = 0b100;
const TAG_EXTERNAL_CONS: u64 = 0b101;
const TAG_SPECIAL: u64 = 0b110;
const TAG_HEAP_CONTROL: u64 = 0b111;

const SMALL_MIN: i64 = -(1_i64 << 60);
const SMALL_MAX: i64 = (1_i64 << 60) - 1;
const MAX_ATOM_INDEX: u32 = (1_u32 << 24) - 1;

const SPECIAL_NIL: u64 = 0;
const SPECIAL_NON_VALUE: u64 = 1;
const NIL_WORD: u64 = (SPECIAL_NIL << TAG_BITS) | TAG_SPECIAL;
const NON_VALUE_WORD: u64 = (SPECIAL_NON_VALUE << TAG_BITS) | TAG_SPECIAL;

const OWNER_SLOT_BITS: u32 = 28;
const OWNER_SLOT_SHIFT: u32 = TAG_BITS;
const OWNER_SLOT_MASK: u64 = (1_u64 << OWNER_SLOT_BITS) - 1;
const MAX_OWNER_SLOT: u32 = OWNER_SLOT_MASK as u32;
const EXTERNAL_OFFSET_SHIFT: u32 = OWNER_SLOT_SHIFT + OWNER_SLOT_BITS;
const EXTERNAL_OFFSET_BITS: u32 = 64 - EXTERNAL_OFFSET_SHIFT;
const MAX_EXTERNAL_OFFSET_WORDS: u64 = (1_u64 << EXTERNAL_OFFSET_BITS) - 1;
const MAX_EXTERNAL_OWNER_WORDS: u64 = 1_u64 << EXTERNAL_OFFSET_BITS;
const MAX_EXTERNAL_OWNER_BYTES: u64 = MAX_EXTERNAL_OWNER_WORDS * 8;
// Current repository evidence used only to check the candidate ranges. The
// attachment size is the exact 64-bit shadow layout in fragment_tournament;
// BEAM IFF chunk lengths are u32 in erly-beam-format; and OTP erl_term.h caps
// tuple arity at 24 bits.
const CURRENT_SHADOW_ATTACHMENT_BYTES: u64 = 16;
const BEAM_IFF_CHUNK_MAX_BYTES: u64 = u32::MAX as u64;
const OTP_MAX_TUPLE_ARITY: u64 = (1_u64 << 24) - 1;
const OTP_MAX_TUPLE_WORDS: u64 = OTP_MAX_TUPLE_ARITY + 1;

const CONTROL_CLASS_SHIFT: u32 = TAG_BITS;
const CONTROL_CLASS_BITS: u32 = 3;
const CONTROL_CLASS_MASK: u64 = (1_u64 << CONTROL_CLASS_BITS) - 1;
const CONTROL_PAYLOAD_SHIFT: u32 = CONTROL_CLASS_SHIFT + CONTROL_CLASS_BITS;
const CONTROL_HEADER: u64 = 0;
const CONTROL_FORWARD: u64 = 1;
const CONTROL_UNINITIALIZED: u64 = 2;
const CONTROL_FREE: u64 = 3;

const HEADER_KIND_SHIFT: u32 = CONTROL_PAYLOAD_SHIFT;
const HEADER_KIND_BITS: u32 = 8;
const HEADER_KIND_MASK: u64 = (1_u64 << HEADER_KIND_BITS) - 1;
const HEADER_PAYLOAD_SHIFT: u32 = HEADER_KIND_SHIFT + HEADER_KIND_BITS;
const HEADER_PAYLOAD_BITS: u32 = 64 - HEADER_PAYLOAD_SHIFT;
const MAX_HEADER_PAYLOAD_WORDS: u64 = (1_u64 << HEADER_PAYLOAD_BITS) - 1;
const MAX_PROCESS_HEAP_WORDS: u64 = 1_u64 << HEADER_PAYLOAD_BITS;
const MAX_FORWARD_OFFSET_WORDS: u64 = MAX_PROCESS_HEAP_WORDS - 1;

const WORD_BYTES: u64 = 8;

const _: () = {
    assert!(TAG_BITS == 3);
    assert!(OWNER_SLOT_BITS == 28);
    assert!(EXTERNAL_OFFSET_BITS == 33);
    assert!(HEADER_KIND_BITS == 8);
    assert!(HEADER_PAYLOAD_BITS == 50);
    assert!(MAX_EXTERNAL_OWNER_BYTES == 64 * 1024 * 1024 * 1024);
    assert!(MAX_OWNER_SLOT as u64 * CURRENT_SHADOW_ATTACHMENT_BYTES == 4_294_967_280);
    assert!(BEAM_IFF_CHUNK_MAX_BYTES < MAX_EXTERNAL_OWNER_BYTES);
    assert!(OTP_MAX_TUPLE_WORDS * WORD_BYTES == 128 * 1024 * 1024);
    assert!(OTP_MAX_TUPLE_WORDS < MAX_EXTERNAL_OWNER_WORDS);
    assert!(MAX_PROCESS_HEAP_WORDS == 1_u64 << 50);
};

#[cfg(not(any(target_pointer_width = "32", target_pointer_width = "64")))]
compile_error!("the term-heap word proof supports only 32-bit and 64-bit pointer targets");

/// Candidate execution value. Explicit alignment keeps process words
/// eight-aligned even on the narrower-pointer fallback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C, align(8))]
struct ExecutionWord(u64);

/// Candidate heap-only control word. There is intentionally no conversion
/// from this type to [`ExecutionWord`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C, align(8))]
struct HeapControlWord(u64);

const _: () = {
    assert!(size_of::<ExecutionWord>() == 8);
    assert!(align_of::<ExecutionWord>() == 8);
    assert!(size_of::<HeapControlWord>() == 8);
    assert!(align_of::<HeapControlWord>() == 8);
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PointerWidth {
    Bits32,
    Bits64,
}

impl PointerWidth {
    #[cfg(target_pointer_width = "32")]
    const HOST: Self = Self::Bits32;
    #[cfg(target_pointer_width = "64")]
    const HOST: Self = Self::Bits64;

    const fn max_address(self) -> u64 {
        match self {
            Self::Bits32 => u32::MAX as u64,
            Self::Bits64 => u64::MAX,
        }
    }

    const fn max_exclusive_address(self) -> u128 {
        self.max_address() as u128 + 1
    }

    fn validate_address(self, address: u64) -> Result<(), WordError> {
        if address <= self.max_address() {
            Ok(())
        } else {
            Err(WordError::AddressExceedsPointerWidth {
                address,
                bits: match self {
                    Self::Bits32 => 32,
                    Self::Bits64 => 64,
                },
            })
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DirectKind {
    Boxed,
    Cons,
}

impl DirectKind {
    const fn tag(self) -> u64 {
        match self {
            Self::Boxed => TAG_PROCESS_BOXED,
            Self::Cons => TAG_PROCESS_CONS,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExternalKind {
    Boxed,
    Cons,
}

impl ExternalKind {
    const fn tag(self) -> u64 {
        match self {
            Self::Boxed => TAG_EXTERNAL_BOXED,
            Self::Cons => TAG_EXTERNAL_CONS,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DirectReference {
    kind: DirectKind,
    address: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ExternalReference {
    kind: ExternalKind,
    owner_slot: u32,
    word_offset: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DecodedExecutionWord {
    Direct(DirectReference),
    Small(i64),
    Atom(u32),
    External(ExternalReference),
    Nil,
    NonValue,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WordError {
    NullDirectAddress,
    UnalignedAddress(u64),
    AddressExceedsPointerWidth { address: u64, bits: u8 },
    ValueOutsideSmallRange(i64),
    AtomIndexOutOfRange(u64),
    OwnerSlotOutOfRange(u64),
    ZeroOwnerSlot,
    ExternalOffsetOutOfRange(u64),
    UnknownSpecial(u64),
    HeapControlEscaped,
    InternalNonValueEscaped,
    NotHeapControl,
    UnknownControlClass(u64),
    UnknownObjectKind(u64),
    HeaderPayloadOutOfRange(u64),
    ForwardOffsetOutOfRange(u64),
    ReservedControlPayload { class: u64, payload: u64 },
    ArithmeticOverflow,
}

impl ExecutionWord {
    fn small(value: i64) -> Result<Self, WordError> {
        if !(SMALL_MIN..=SMALL_MAX).contains(&value) {
            return Err(WordError::ValueOutsideSmallRange(value));
        }
        Ok(Self(((value as u64) << TAG_BITS) | TAG_SMALL))
    }

    fn atom(index: u32) -> Result<Self, WordError> {
        if index > MAX_ATOM_INDEX {
            return Err(WordError::AtomIndexOutOfRange(u64::from(index)));
        }
        Ok(Self((u64::from(index) << TAG_BITS) | TAG_ATOM))
    }

    const fn nil() -> Self {
        Self(NIL_WORD)
    }

    const fn non_value() -> Self {
        Self(NON_VALUE_WORD)
    }

    fn direct<T>(pointer: NonNull<T>, kind: DirectKind) -> Result<Self, WordError> {
        let address = pointer.as_ptr().expose_provenance() as u64;
        Self::direct_address(address, kind, PointerWidth::HOST)
    }

    fn direct_address(
        address: u64,
        kind: DirectKind,
        width: PointerWidth,
    ) -> Result<Self, WordError> {
        if address == 0 {
            return Err(WordError::NullDirectAddress);
        }
        if address & TAG_MASK != 0 {
            return Err(WordError::UnalignedAddress(address));
        }
        width.validate_address(address)?;
        Ok(Self(address | kind.tag()))
    }

    fn external(kind: ExternalKind, owner_slot: u32, word_offset: u64) -> Result<Self, WordError> {
        if owner_slot == 0 {
            return Err(WordError::ZeroOwnerSlot);
        }
        if owner_slot > MAX_OWNER_SLOT {
            return Err(WordError::OwnerSlotOutOfRange(u64::from(owner_slot)));
        }
        if word_offset > MAX_EXTERNAL_OFFSET_WORDS {
            return Err(WordError::ExternalOffsetOutOfRange(word_offset));
        }
        Ok(Self(
            (word_offset << EXTERNAL_OFFSET_SHIFT)
                | (u64::from(owner_slot) << OWNER_SLOT_SHIFT)
                | kind.tag(),
        ))
    }

    const fn raw(self) -> u64 {
        self.0
    }

    fn decode(self, width: PointerWidth) -> Result<DecodedExecutionWord, WordError> {
        decode_execution_word(self.0, width)
    }

    fn decode_public(self, width: PointerWidth) -> Result<DecodedExecutionWord, WordError> {
        match self.decode(width)? {
            DecodedExecutionWord::NonValue => Err(WordError::InternalNonValueEscaped),
            public => Ok(public),
        }
    }

    /// Recover an exposed pointer without dereferencing it. Safe pointer
    /// creation does not authenticate an arbitrary raw address; the production
    /// RegionSet still has to prove allocation membership before any load.
    fn recover_exposed<T>(self, expected: DirectKind) -> Result<NonNull<T>, WordError> {
        let DecodedExecutionWord::Direct(reference) = self.decode(PointerWidth::HOST)? else {
            return Err(WordError::HeapControlEscaped);
        };
        if reference.kind != expected {
            return Err(WordError::HeapControlEscaped);
        }
        let address = usize::try_from(reference.address).map_err(|_| {
            WordError::AddressExceedsPointerWidth {
                address: reference.address,
                bits: usize::BITS as u8,
            }
        })?;
        NonNull::new(core::ptr::with_exposed_provenance_mut(address))
            .ok_or(WordError::NullDirectAddress)
    }
}

fn decode_execution_word(raw: u64, width: PointerWidth) -> Result<DecodedExecutionWord, WordError> {
    match raw & TAG_MASK {
        TAG_PROCESS_BOXED | TAG_PROCESS_CONS => {
            let address = raw & !TAG_MASK;
            if address == 0 {
                return Err(WordError::NullDirectAddress);
            }
            width.validate_address(address)?;
            let kind = if raw & TAG_MASK == TAG_PROCESS_BOXED {
                DirectKind::Boxed
            } else {
                DirectKind::Cons
            };
            Ok(DecodedExecutionWord::Direct(DirectReference {
                kind,
                address,
            }))
        }
        TAG_SMALL => Ok(DecodedExecutionWord::Small((raw as i64) >> TAG_BITS)),
        TAG_ATOM => {
            let index = raw >> TAG_BITS;
            if index > u64::from(MAX_ATOM_INDEX) {
                return Err(WordError::AtomIndexOutOfRange(index));
            }
            Ok(DecodedExecutionWord::Atom(index as u32))
        }
        TAG_EXTERNAL_BOXED | TAG_EXTERNAL_CONS => {
            let owner_slot = (raw >> OWNER_SLOT_SHIFT) & OWNER_SLOT_MASK;
            if owner_slot == 0 {
                return Err(WordError::ZeroOwnerSlot);
            }
            let kind = if raw & TAG_MASK == TAG_EXTERNAL_BOXED {
                ExternalKind::Boxed
            } else {
                ExternalKind::Cons
            };
            Ok(DecodedExecutionWord::External(ExternalReference {
                kind,
                owner_slot: owner_slot as u32,
                word_offset: raw >> EXTERNAL_OFFSET_SHIFT,
            }))
        }
        TAG_SPECIAL => match raw {
            NIL_WORD => Ok(DecodedExecutionWord::Nil),
            NON_VALUE_WORD => Ok(DecodedExecutionWord::NonValue),
            _ => Err(WordError::UnknownSpecial(raw >> TAG_BITS)),
        },
        TAG_HEAP_CONTROL => Err(WordError::HeapControlEscaped),
        _ => unreachable!("three-bit primary tag covers every bit pattern"),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum ObjectKind {
    Tuple = 1,
    Float = 2,
    BigInt = 3,
    Ref = 4,
    MagicRef = 5,
    Fun = 6,
    Port = 7,
    Resource = 8,
    Pid = 9,
    FlatMap = 10,
    HamtMap = 11,
    Binary = 12,
    BitBinary = 13,
    MatchContext = 14,
    NativeRecord = 15,
    LegacyOwned = 16,
}

impl ObjectKind {
    const ALL: [Self; 16] = [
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
        Self::LegacyOwned,
    ];

    fn from_code(code: u64) -> Result<Self, WordError> {
        Self::ALL
            .into_iter()
            .find(|kind| *kind as u64 == code)
            .ok_or(WordError::UnknownObjectKind(code))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ObjectHeader {
    kind: ObjectKind,
    payload_words: u64,
}

impl ObjectHeader {
    fn total_words(self) -> Result<u64, WordError> {
        self.payload_words
            .checked_add(1)
            .ok_or(WordError::ArithmeticOverflow)
    }

    fn total_bytes(self) -> Result<u64, WordError> {
        self.total_words()?
            .checked_mul(WORD_BYTES)
            .ok_or(WordError::ArithmeticOverflow)
    }

    fn validate_for(self, width: PointerWidth) -> Result<(), WordError> {
        let bytes = u128::from(self.total_bytes()?);
        if bytes <= width.max_exclusive_address() {
            Ok(())
        } else {
            Err(WordError::AddressExceedsPointerWidth {
                address: self.total_bytes()?,
                bits: match width {
                    PointerWidth::Bits32 => 32,
                    PointerWidth::Bits64 => 64,
                },
            })
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HeapControl {
    Header(ObjectHeader),
    Forward { to_space_word_offset: u64 },
    Uninitialized,
    Free,
}

impl HeapControlWord {
    fn header(kind: ObjectKind, payload_words: u64) -> Result<Self, WordError> {
        if payload_words > MAX_HEADER_PAYLOAD_WORDS {
            return Err(WordError::HeaderPayloadOutOfRange(payload_words));
        }
        Ok(Self(
            (payload_words << HEADER_PAYLOAD_SHIFT)
                | ((kind as u64) << HEADER_KIND_SHIFT)
                | (CONTROL_HEADER << CONTROL_CLASS_SHIFT)
                | TAG_HEAP_CONTROL,
        ))
    }

    fn forward(to_space_word_offset: u64) -> Result<Self, WordError> {
        if to_space_word_offset > MAX_FORWARD_OFFSET_WORDS {
            return Err(WordError::ForwardOffsetOutOfRange(to_space_word_offset));
        }
        Ok(Self(
            (to_space_word_offset << CONTROL_PAYLOAD_SHIFT)
                | (CONTROL_FORWARD << CONTROL_CLASS_SHIFT)
                | TAG_HEAP_CONTROL,
        ))
    }

    const fn uninitialized() -> Self {
        Self((CONTROL_UNINITIALIZED << CONTROL_CLASS_SHIFT) | TAG_HEAP_CONTROL)
    }

    const fn free() -> Self {
        Self((CONTROL_FREE << CONTROL_CLASS_SHIFT) | TAG_HEAP_CONTROL)
    }

    const fn raw(self) -> u64 {
        self.0
    }

    fn decode(self) -> Result<HeapControl, WordError> {
        decode_heap_control(self.0)
    }
}

fn decode_heap_control(raw: u64) -> Result<HeapControl, WordError> {
    if raw & TAG_MASK != TAG_HEAP_CONTROL {
        return Err(WordError::NotHeapControl);
    }
    let class = (raw >> CONTROL_CLASS_SHIFT) & CONTROL_CLASS_MASK;
    match class {
        CONTROL_HEADER => {
            let kind = (raw >> HEADER_KIND_SHIFT) & HEADER_KIND_MASK;
            Ok(HeapControl::Header(ObjectHeader {
                kind: ObjectKind::from_code(kind)?,
                payload_words: raw >> HEADER_PAYLOAD_SHIFT,
            }))
        }
        CONTROL_FORWARD => {
            let offset = raw >> CONTROL_PAYLOAD_SHIFT;
            if offset > MAX_FORWARD_OFFSET_WORDS {
                return Err(WordError::ForwardOffsetOutOfRange(offset));
            }
            Ok(HeapControl::Forward {
                to_space_word_offset: offset,
            })
        }
        CONTROL_UNINITIALIZED | CONTROL_FREE => {
            let payload = raw >> CONTROL_PAYLOAD_SHIFT;
            if payload != 0 {
                return Err(WordError::ReservedControlPayload { class, payload });
            }
            if class == CONTROL_UNINITIALIZED {
                Ok(HeapControl::Uninitialized)
            } else {
                Ok(HeapControl::Free)
            }
        }
        _ => Err(WordError::UnknownControlClass(class)),
    }
}

fn resolve_forward(
    control: HeapControlWord,
    to_space_words: u64,
    width: PointerWidth,
) -> Result<u64, ResolutionError> {
    let HeapControl::Forward {
        to_space_word_offset,
    } = control.decode().map_err(ResolutionError::Word)?
    else {
        return Err(ResolutionError::NotForwarding);
    };
    if to_space_word_offset >= to_space_words {
        return Err(ResolutionError::ExternalBounds {
            offset: to_space_word_offset,
            words: 1,
            owner_words: to_space_words,
        });
    }
    let byte_offset = to_space_word_offset
        .checked_mul(WORD_BYTES)
        .ok_or(ResolutionError::ArithmeticOverflow)?;
    width
        .validate_address(byte_offset)
        .map_err(ResolutionError::Word)?;
    Ok(byte_offset)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AccessTicket {
    epoch: NonZeroU64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct OwnerEntry {
    base_address: u64,
    words: u64,
    /// Proof-harness result of the future stopped-process root/interior scan.
    /// This is not a proposed per-word counter or runtime refcount.
    proof_live_edges: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SlotQuiescence {
    slot: u32,
    epoch: NonZeroU64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ResolvedExternal {
    kind: ExternalKind,
    absolute_address: u64,
    byte_len: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResolutionError {
    Word(WordError),
    ZeroEpoch,
    StaleEpoch {
        expected: u64,
        actual: u64,
    },
    EpochExhausted,
    InvalidOwnerSlot(u32),
    DuplicateOwnerSlot(u32),
    MissingOwnerSlot(u32),
    NullOwnerBase,
    UnalignedOwnerBase(u64),
    InvalidOwnerWords(u64),
    LiveEdgeOverflow(u32),
    LiveEdgeUnderflow(u32),
    SlotStillLive {
        slot: u32,
        edges: u64,
    },
    StaleQuiescence,
    NotExternal,
    NotForwarding,
    ZeroObjectWords,
    ExternalBounds {
        offset: u64,
        words: u64,
        owner_words: u64,
    },
    ArithmeticOverflow,
    AddressSpaceExceeded {
        end: u128,
        bits: u8,
    },
}

#[derive(Debug)]
struct OwnerTable {
    width: PointerWidth,
    epoch: NonZeroU64,
    entries: BTreeMap<u32, OwnerEntry>,
}

impl OwnerTable {
    fn new(epoch: u64, width: PointerWidth) -> Result<Self, ResolutionError> {
        Ok(Self {
            width,
            epoch: NonZeroU64::new(epoch).ok_or(ResolutionError::ZeroEpoch)?,
            entries: BTreeMap::new(),
        })
    }

    fn ticket(&self) -> AccessTicket {
        AccessTicket { epoch: self.epoch }
    }

    fn attach(&mut self, slot: u32, base_address: u64, words: u64) -> Result<(), ResolutionError> {
        validate_owner(slot, base_address, words, self.width)?;
        if self.entries.contains_key(&slot) {
            return Err(ResolutionError::DuplicateOwnerSlot(slot));
        }
        self.entries.insert(
            slot,
            OwnerEntry {
                base_address,
                words,
                proof_live_edges: 0,
            },
        );
        Ok(())
    }

    /// Record one edge found by the proof harness's modeled stopped-process
    /// root/interior scan. Production projection must not call this per word.
    fn proof_record_scanned_edge(&mut self, slot: u32) -> Result<(), ResolutionError> {
        let entry = self
            .entries
            .get_mut(&slot)
            .ok_or(ResolutionError::MissingOwnerSlot(slot))?;
        entry.proof_live_edges = entry
            .proof_live_edges
            .checked_add(1)
            .ok_or(ResolutionError::LiveEdgeOverflow(slot))?;
        Ok(())
    }

    /// Remove one modeled scan edge after the proof harness rewrites or drops
    /// its root. This is not a proposed hot-path owner operation.
    fn proof_release_scanned_edge(&mut self, slot: u32) -> Result<(), ResolutionError> {
        let entry = self
            .entries
            .get_mut(&slot)
            .ok_or(ResolutionError::MissingOwnerSlot(slot))?;
        entry.proof_live_edges = entry
            .proof_live_edges
            .checked_sub(1)
            .ok_or(ResolutionError::LiveEdgeUnderflow(slot))?;
        Ok(())
    }

    fn prove_quiescent(&self, slot: u32) -> Result<SlotQuiescence, ResolutionError> {
        let entry = self
            .entries
            .get(&slot)
            .ok_or(ResolutionError::MissingOwnerSlot(slot))?;
        if entry.proof_live_edges != 0 {
            return Err(ResolutionError::SlotStillLive {
                slot,
                edges: entry.proof_live_edges,
            });
        }
        Ok(SlotQuiescence {
            slot,
            epoch: self.epoch,
        })
    }

    fn replace_quiescent(
        &mut self,
        proof: SlotQuiescence,
        base_address: u64,
        words: u64,
    ) -> Result<(), ResolutionError> {
        validate_owner(proof.slot, base_address, words, self.width)?;
        if proof.epoch != self.epoch {
            return Err(ResolutionError::StaleQuiescence);
        }
        let entry = self
            .entries
            .get(&proof.slot)
            .ok_or(ResolutionError::MissingOwnerSlot(proof.slot))?;
        if entry.proof_live_edges != 0 {
            return Err(ResolutionError::SlotStillLive {
                slot: proof.slot,
                edges: entry.proof_live_edges,
            });
        }
        let next_epoch = self
            .epoch
            .get()
            .checked_add(1)
            .and_then(NonZeroU64::new)
            .ok_or(ResolutionError::EpochExhausted)?;
        self.entries.insert(
            proof.slot,
            OwnerEntry {
                base_address,
                words,
                proof_live_edges: 0,
            },
        );
        self.epoch = next_epoch;
        Ok(())
    }

    fn resolve(
        &self,
        word: ExecutionWord,
        ticket: AccessTicket,
        object_words: u64,
    ) -> Result<ResolvedExternal, ResolutionError> {
        if ticket.epoch != self.epoch {
            return Err(ResolutionError::StaleEpoch {
                expected: self.epoch.get(),
                actual: ticket.epoch.get(),
            });
        }
        let DecodedExecutionWord::External(reference) =
            word.decode(self.width).map_err(ResolutionError::Word)?
        else {
            return Err(ResolutionError::NotExternal);
        };
        if object_words == 0 {
            return Err(ResolutionError::ZeroObjectWords);
        }
        let entry = self
            .entries
            .get(&reference.owner_slot)
            .ok_or(ResolutionError::MissingOwnerSlot(reference.owner_slot))?;
        let end_words = reference
            .word_offset
            .checked_add(object_words)
            .ok_or(ResolutionError::ArithmeticOverflow)?;
        if end_words > entry.words {
            return Err(ResolutionError::ExternalBounds {
                offset: reference.word_offset,
                words: object_words,
                owner_words: entry.words,
            });
        }
        let byte_offset = reference
            .word_offset
            .checked_mul(WORD_BYTES)
            .ok_or(ResolutionError::ArithmeticOverflow)?;
        let byte_len = object_words
            .checked_mul(WORD_BYTES)
            .ok_or(ResolutionError::ArithmeticOverflow)?;
        let absolute_address = u128::from(entry.base_address)
            .checked_add(u128::from(byte_offset))
            .ok_or(ResolutionError::ArithmeticOverflow)?;
        let absolute_end = absolute_address
            .checked_add(u128::from(byte_len))
            .ok_or(ResolutionError::ArithmeticOverflow)?;
        if absolute_end > self.width.max_exclusive_address() {
            return Err(ResolutionError::AddressSpaceExceeded {
                end: absolute_end,
                bits: match self.width {
                    PointerWidth::Bits32 => 32,
                    PointerWidth::Bits64 => 64,
                },
            });
        }
        Ok(ResolvedExternal {
            kind: reference.kind,
            absolute_address: u64::try_from(absolute_address)
                .map_err(|_| ResolutionError::ArithmeticOverflow)?,
            byte_len,
        })
    }
}

fn validate_owner(
    slot: u32,
    base_address: u64,
    words: u64,
    width: PointerWidth,
) -> Result<(), ResolutionError> {
    if slot == 0 || slot > MAX_OWNER_SLOT {
        return Err(ResolutionError::InvalidOwnerSlot(slot));
    }
    if base_address == 0 {
        return Err(ResolutionError::NullOwnerBase);
    }
    if base_address & TAG_MASK != 0 {
        return Err(ResolutionError::UnalignedOwnerBase(base_address));
    }
    if words == 0 || words > MAX_EXTERNAL_OWNER_WORDS {
        return Err(ResolutionError::InvalidOwnerWords(words));
    }
    let owner_bytes = u128::from(words)
        .checked_mul(u128::from(WORD_BYTES))
        .ok_or(ResolutionError::ArithmeticOverflow)?;
    let owner_end = u128::from(base_address)
        .checked_add(owner_bytes)
        .ok_or(ResolutionError::ArithmeticOverflow)?;
    if owner_end > width.max_exclusive_address() {
        return Err(ResolutionError::AddressSpaceExceeded {
            end: owner_end,
            bits: match width {
                PointerWidth::Bits32 => 32,
                PointerWidth::Bits64 => 64,
            },
        });
    }
    Ok(())
}

#[test]
fn candidate_layout_is_exact_and_primary_tags_are_disjoint() {
    assert_eq!(size_of::<ExecutionWord>(), 8);
    assert_eq!(align_of::<ExecutionWord>(), 8);
    assert_eq!(size_of::<HeapControlWord>(), 8);
    assert_eq!(align_of::<HeapControlWord>(), 8);
    assert_eq!(size_of::<ExecutionWord>(), size_of::<u64>());

    let tags = [
        TAG_PROCESS_BOXED,
        TAG_PROCESS_CONS,
        TAG_SMALL,
        TAG_ATOM,
        TAG_EXTERNAL_BOXED,
        TAG_EXTERNAL_CONS,
        TAG_SPECIAL,
        TAG_HEAP_CONTROL,
    ];
    for (index, tag) in tags.into_iter().enumerate() {
        assert_eq!(tag as usize, index);
        assert_eq!(tag & !TAG_MASK, 0);
    }
}

#[test]
fn direct_pointer_round_trips_exposed_provenance_without_dereference() {
    let mut allocation = Box::new(ExecutionWord::nil());
    let pointer = NonNull::from(allocation.as_mut());
    let address = pointer.as_ptr().expose_provenance();
    let word = ExecutionWord::direct(pointer, DirectKind::Boxed).unwrap();
    let recovered = word
        .recover_exposed::<ExecutionWord>(DirectKind::Boxed)
        .unwrap();

    assert_eq!(word.raw() & TAG_MASK, TAG_PROCESS_BOXED);
    assert_eq!(recovered.as_ptr().addr(), pointer.as_ptr().addr());
    assert_eq!(recovered.as_ptr().expose_provenance(), address);
    // Keep the allocation alive through every address/provenance comparison.
    drop(allocation);
}

#[test]
fn direct_layout_uses_bit_48_and_every_higher_address_bit_as_payload() {
    for address in [1_u64 << 48, (1_u64 << 57) | (1_u64 << 48), !TAG_MASK] {
        let word =
            ExecutionWord::direct_address(address, DirectKind::Cons, PointerWidth::Bits64).unwrap();
        assert_eq!(
            word.decode(PointerWidth::Bits64).unwrap(),
            DecodedExecutionWord::Direct(DirectReference {
                kind: DirectKind::Cons,
                address,
            })
        );
    }
}

#[test]
fn direct_structural_decoder_rejects_null_alignment_and_narrow_overflow() {
    assert_eq!(
        ExecutionWord::direct_address(0, DirectKind::Boxed, PointerWidth::Bits64),
        Err(WordError::NullDirectAddress)
    );
    assert_eq!(
        ExecutionWord::direct_address(0x1001, DirectKind::Boxed, PointerWidth::Bits64),
        Err(WordError::UnalignedAddress(0x1001))
    );
    assert!(matches!(
        ExecutionWord::direct_address(1_u64 << 32, DirectKind::Boxed, PointerWidth::Bits32),
        Err(WordError::AddressExceedsPointerWidth { bits: 32, .. })
    ));

    for raw in [TAG_PROCESS_BOXED, TAG_PROCESS_CONS] {
        assert_eq!(
            decode_execution_word(raw, PointerWidth::Bits64),
            Err(WordError::NullDirectAddress)
        );
    }
}

#[test]
fn same_u64_encoding_has_a_checked_narrow_pointer_fallback() {
    let max_aligned_32 = u64::from(u32::MAX) & !TAG_MASK;
    let boxed =
        ExecutionWord::direct_address(max_aligned_32, DirectKind::Boxed, PointerWidth::Bits32)
            .unwrap();
    assert_eq!(size_of::<ExecutionWord>(), 8);
    assert_eq!(boxed.raw(), max_aligned_32 | TAG_PROCESS_BOXED);
    assert_eq!(
        boxed.decode(PointerWidth::Bits32).unwrap(),
        DecodedExecutionWord::Direct(DirectReference {
            kind: DirectKind::Boxed,
            address: max_aligned_32,
        })
    );

    let mut table = OwnerTable::new(1, PointerWidth::Bits32).unwrap();
    table.attach(1, 0x1000, 16).unwrap();
    let external = ExecutionWord::external(ExternalKind::Cons, 1, 15).unwrap();
    assert_eq!(
        table
            .resolve(external, table.ticket(), 1)
            .unwrap()
            .absolute_address,
        0x1078
    );

    let huge = ObjectHeader {
        kind: ObjectKind::Tuple,
        payload_words: MAX_HEADER_PAYLOAD_WORDS,
    };
    assert!(matches!(
        huge.validate_for(PointerWidth::Bits32),
        Err(WordError::AddressExceedsPointerWidth { bits: 32, .. })
    ));
    assert!(
        ObjectHeader {
            kind: ObjectKind::Tuple,
            payload_words: 1023,
        }
        .validate_for(PointerWidth::Bits32)
        .is_ok()
    );
}

#[test]
fn immediate_boundaries_and_reserved_forms_are_checked() {
    for value in [SMALL_MIN, -1, 0, 1, SMALL_MAX] {
        assert_eq!(
            ExecutionWord::small(value)
                .unwrap()
                .decode(PointerWidth::HOST)
                .unwrap(),
            DecodedExecutionWord::Small(value)
        );
    }
    assert_eq!(
        ExecutionWord::small(SMALL_MIN - 1),
        Err(WordError::ValueOutsideSmallRange(SMALL_MIN - 1))
    );
    assert_eq!(
        ExecutionWord::small(SMALL_MAX + 1),
        Err(WordError::ValueOutsideSmallRange(SMALL_MAX + 1))
    );
    assert_eq!(
        ExecutionWord::atom(MAX_ATOM_INDEX)
            .unwrap()
            .decode(PointerWidth::HOST)
            .unwrap(),
        DecodedExecutionWord::Atom(MAX_ATOM_INDEX)
    );
    assert!(matches!(
        decode_execution_word(
            ((u64::from(MAX_ATOM_INDEX) + 1) << TAG_BITS) | TAG_ATOM,
            PointerWidth::HOST
        ),
        Err(WordError::AtomIndexOutOfRange(_))
    ));
    assert_eq!(
        ExecutionWord::nil().decode_public(PointerWidth::HOST),
        Ok(DecodedExecutionWord::Nil)
    );
    assert_eq!(
        ExecutionWord::non_value().decode_public(PointerWidth::HOST),
        Err(WordError::InternalNonValueEscaped)
    );
    assert_eq!(
        decode_execution_word((2 << TAG_BITS) | TAG_SPECIAL, PointerWidth::HOST),
        Err(WordError::UnknownSpecial(2))
    );
}

#[test]
fn external_range_boundaries_are_exact() {
    let max = ExecutionWord::external(
        ExternalKind::Boxed,
        MAX_OWNER_SLOT,
        MAX_EXTERNAL_OFFSET_WORDS,
    )
    .unwrap();
    assert_eq!(
        max.decode(PointerWidth::Bits64).unwrap(),
        DecodedExecutionWord::External(ExternalReference {
            kind: ExternalKind::Boxed,
            owner_slot: MAX_OWNER_SLOT,
            word_offset: MAX_EXTERNAL_OFFSET_WORDS,
        })
    );
    assert_eq!(MAX_EXTERNAL_OWNER_BYTES, 64 * 1024 * 1024 * 1024);
    assert_eq!(
        u64::from(MAX_OWNER_SLOT) * CURRENT_SHADOW_ATTACHMENT_BYTES,
        4_294_967_280
    );
    assert_eq!(OTP_MAX_TUPLE_WORDS * WORD_BYTES, 128 * 1024 * 1024);
    assert_eq!(
        ExecutionWord::external(ExternalKind::Cons, 0, 0),
        Err(WordError::ZeroOwnerSlot)
    );
    assert_eq!(
        ExecutionWord::external(ExternalKind::Cons, 1, MAX_EXTERNAL_OFFSET_WORDS + 1),
        Err(WordError::ExternalOffsetOutOfRange(
            MAX_EXTERNAL_OFFSET_WORDS + 1
        ))
    );
}

#[test]
fn owner_resolution_checks_epoch_bounds_and_arithmetic() {
    let mut table = OwnerTable::new(7, PointerWidth::Bits64).unwrap();
    table.attach(9, 0x8000, 64).unwrap();
    let ticket = table.ticket();
    let word = ExecutionWord::external(ExternalKind::Boxed, 9, 60).unwrap();
    assert_eq!(
        table.resolve(word, ticket, 4).unwrap(),
        ResolvedExternal {
            kind: ExternalKind::Boxed,
            absolute_address: 0x81e0,
            byte_len: 32,
        }
    );
    assert_eq!(
        table.resolve(word, ticket, 5),
        Err(ResolutionError::ExternalBounds {
            offset: 60,
            words: 5,
            owner_words: 64,
        })
    );
    assert_eq!(
        table.resolve(word, ticket, u64::MAX),
        Err(ResolutionError::ArithmeticOverflow)
    );
    assert!(matches!(
        OwnerTable::new(0, PointerWidth::Bits64),
        Err(ResolutionError::ZeroEpoch)
    ));
}

#[test]
fn owner_attachment_validates_its_complete_address_extent() {
    let last_aligned_64 = u64::MAX - 7;
    let mut wide = OwnerTable::new(1, PointerWidth::Bits64).unwrap();
    wide.attach(1, last_aligned_64, 1).unwrap();
    let final_word = ExecutionWord::external(ExternalKind::Boxed, 1, 0).unwrap();
    assert_eq!(
        wide.resolve(final_word, wide.ticket(), 1).unwrap(),
        ResolvedExternal {
            kind: ExternalKind::Boxed,
            absolute_address: last_aligned_64,
            byte_len: 8,
        }
    );
    assert_eq!(
        wide.attach(2, last_aligned_64, 2),
        Err(ResolutionError::AddressSpaceExceeded {
            end: (1_u128 << 64) + 8,
            bits: 64,
        })
    );
    wide.attach(3, 0x1000, MAX_EXTERNAL_OWNER_WORDS).unwrap();

    let mut narrow = OwnerTable::new(1, PointerWidth::Bits32).unwrap();
    let last_aligned_32 = u64::from(u32::MAX) - 7;
    narrow.attach(1, last_aligned_32, 1).unwrap();
    assert_eq!(
        narrow.attach(2, last_aligned_32, 2),
        Err(ResolutionError::AddressSpaceExceeded {
            end: (1_u128 << 32) + 8,
            bits: 32,
        })
    );
    assert!(matches!(
        narrow.attach(3, 0x1000, MAX_EXTERNAL_OWNER_WORDS),
        Err(ResolutionError::AddressSpaceExceeded { bits: 32, .. })
    ));
    assert_eq!(narrow.attach(4, 0, 1), Err(ResolutionError::NullOwnerBase));
}

#[test]
fn slot_reuse_requires_quiescence_and_invalidates_old_access_tickets() {
    let mut table = OwnerTable::new(41, PointerWidth::Bits64).unwrap();
    table.attach(3, 0x1000, 32).unwrap();
    let word = ExecutionWord::external(ExternalKind::Cons, 3, 4).unwrap();
    let old_ticket = table.ticket();
    table.proof_record_scanned_edge(3).unwrap();
    assert_eq!(
        table.prove_quiescent(3),
        Err(ResolutionError::SlotStillLive { slot: 3, edges: 1 })
    );
    table.proof_release_scanned_edge(3).unwrap();
    let proof = table.prove_quiescent(3).unwrap();
    table.replace_quiescent(proof, 0x4000, 64).unwrap();

    assert_eq!(
        table.resolve(word, old_ticket, 1),
        Err(ResolutionError::StaleEpoch {
            expected: 42,
            actual: 41,
        })
    );
    assert_eq!(
        table
            .resolve(word, table.ticket(), 1)
            .unwrap()
            .absolute_address,
        0x4020
    );
    // Resolving the same bits against the replacement is sound only because
    // the quiescence proof established that no old execution edge survives.
}

#[test]
fn attachment_epoch_exhaustion_is_terminal_and_never_wraps() {
    let mut table = OwnerTable::new(u64::MAX, PointerWidth::Bits64).unwrap();
    table.attach(1, 0x1000, 1).unwrap();
    let proof = table.prove_quiescent(1).unwrap();
    assert_eq!(
        table.replace_quiescent(proof, 0x2000, 1),
        Err(ResolutionError::EpochExhausted)
    );
    assert_eq!(table.ticket().epoch.get(), u64::MAX);
    assert_eq!(table.entries.get(&1).unwrap().base_address, 0x1000);
}

#[test]
fn headers_cover_the_process_heap_ceiling_and_reject_unknown_kinds() {
    let max = HeapControlWord::header(ObjectKind::LegacyOwned, MAX_HEADER_PAYLOAD_WORDS).unwrap();
    assert_eq!(
        max.decode().unwrap(),
        HeapControl::Header(ObjectHeader {
            kind: ObjectKind::LegacyOwned,
            payload_words: MAX_HEADER_PAYLOAD_WORDS,
        })
    );
    let HeapControl::Header(header) = max.decode().unwrap() else {
        unreachable!();
    };
    assert_eq!(header.total_words().unwrap(), MAX_PROCESS_HEAP_WORDS);
    assert_eq!(header.total_bytes().unwrap(), 1_u64 << 53);
    assert_eq!(
        HeapControlWord::header(ObjectKind::Tuple, MAX_HEADER_PAYLOAD_WORDS + 1),
        Err(WordError::HeaderPayloadOutOfRange(
            MAX_HEADER_PAYLOAD_WORDS + 1
        ))
    );

    let unknown_kind = (17_u64 << HEADER_KIND_SHIFT) | TAG_HEAP_CONTROL;
    assert_eq!(
        decode_heap_control(unknown_kind),
        Err(WordError::UnknownObjectKind(17))
    );
    assert_eq!(
        decode_heap_control(TAG_HEAP_CONTROL),
        Err(WordError::UnknownObjectKind(0))
    );
}

#[test]
fn forwarding_and_sentinels_are_heap_private_and_checked() {
    let max = HeapControlWord::forward(MAX_FORWARD_OFFSET_WORDS).unwrap();
    assert_eq!(
        max.decode().unwrap(),
        HeapControl::Forward {
            to_space_word_offset: MAX_FORWARD_OFFSET_WORDS,
        }
    );
    assert_eq!(
        HeapControlWord::forward(MAX_FORWARD_OFFSET_WORDS + 1),
        Err(WordError::ForwardOffsetOutOfRange(
            MAX_FORWARD_OFFSET_WORDS + 1
        ))
    );
    assert_eq!(
        resolve_forward(
            HeapControlWord::forward(7).unwrap(),
            8,
            PointerWidth::Bits64
        ),
        Ok(56)
    );
    assert!(matches!(
        resolve_forward(
            HeapControlWord::forward(8).unwrap(),
            8,
            PointerWidth::Bits64
        ),
        Err(ResolutionError::ExternalBounds { .. })
    ));

    for control in [
        HeapControlWord::header(ObjectKind::Tuple, 0).unwrap(),
        HeapControlWord::forward(0).unwrap(),
        HeapControlWord::uninitialized(),
        HeapControlWord::free(),
    ] {
        assert_eq!(
            decode_execution_word(control.raw(), PointerWidth::HOST),
            Err(WordError::HeapControlEscaped)
        );
    }

    let dirty_uninitialized = HeapControlWord(
        (1_u64 << CONTROL_PAYLOAD_SHIFT)
            | (CONTROL_UNINITIALIZED << CONTROL_CLASS_SHIFT)
            | TAG_HEAP_CONTROL,
    );
    assert_eq!(
        dirty_uninitialized.decode(),
        Err(WordError::ReservedControlPayload {
            class: CONTROL_UNINITIALIZED,
            payload: 1,
        })
    );
    for class in 4_u64..=7 {
        assert_eq!(
            decode_heap_control((class << CONTROL_CLASS_SHIFT) | TAG_HEAP_CONTROL),
            Err(WordError::UnknownControlClass(class))
        );
    }
}

proptest! {
    #[test]
    fn every_i61_round_trips(value in SMALL_MIN..=SMALL_MAX) {
        let word = ExecutionWord::small(value).unwrap();
        prop_assert_eq!(
            word.decode(PointerWidth::HOST).unwrap(),
            DecodedExecutionWord::Small(value)
        );
    }

    #[test]
    fn every_valid_atom_index_round_trips(index in 0_u32..=MAX_ATOM_INDEX) {
        let word = ExecutionWord::atom(index).unwrap();
        prop_assert_eq!(
            word.decode(PointerWidth::HOST).unwrap(),
            DecodedExecutionWord::Atom(index)
        );
    }

    #[test]
    fn external_owner_and_offset_round_trip(
        owner_slot in 1_u32..=MAX_OWNER_SLOT,
        word_offset in 0_u64..=MAX_EXTERNAL_OFFSET_WORDS,
        cons in any::<bool>(),
    ) {
        let kind = if cons { ExternalKind::Cons } else { ExternalKind::Boxed };
        let word = ExecutionWord::external(kind, owner_slot, word_offset).unwrap();
        prop_assert_eq!(
            word.decode(PointerWidth::Bits64).unwrap(),
            DecodedExecutionWord::External(ExternalReference {
                kind,
                owner_slot,
                word_offset,
            })
        );
    }

    #[test]
    fn every_selected_object_header_round_trips(
        kind_code in 1_u8..=ObjectKind::LegacyOwned as u8,
        payload_words in 0_u64..=MAX_HEADER_PAYLOAD_WORDS,
    ) {
        let kind = ObjectKind::from_code(u64::from(kind_code)).unwrap();
        let word = HeapControlWord::header(kind, payload_words).unwrap();
        prop_assert_eq!(
            word.decode().unwrap(),
            HeapControl::Header(ObjectHeader { kind, payload_words })
        );
        prop_assert_eq!(word.raw() & TAG_MASK, TAG_HEAP_CONTROL);
    }

    #[test]
    fn every_process_heap_forwarding_offset_round_trips(
        offset in 0_u64..=MAX_FORWARD_OFFSET_WORDS,
    ) {
        let word = HeapControlWord::forward(offset).unwrap();
        prop_assert_eq!(
            word.decode().unwrap(),
            HeapControl::Forward { to_space_word_offset: offset }
        );
    }

    #[test]
    fn narrower_direct_address_encoding_is_the_same_u64(address in any::<u32>()) {
        let aligned = u64::from(address) & !TAG_MASK;
        prop_assume!(aligned != 0);
        let word = ExecutionWord::direct_address(
            aligned,
            DirectKind::Cons,
            PointerWidth::Bits32,
        ).unwrap();
        prop_assert_eq!(word.raw(), aligned | TAG_PROCESS_CONS);
        prop_assert_eq!(
            word.decode(PointerWidth::Bits32).unwrap(),
            DecodedExecutionWord::Direct(DirectReference {
                kind: DirectKind::Cons,
                address: aligned,
            })
        );
    }

    #[test]
    fn slot_zero_is_structurally_rejected_for_every_external_offset(
        word_offset in 0_u64..=MAX_EXTERNAL_OFFSET_WORDS,
        cons in any::<bool>(),
    ) {
        let tag = if cons { TAG_EXTERNAL_CONS } else { TAG_EXTERNAL_BOXED };
        let raw = (word_offset << EXTERNAL_OFFSET_SHIFT) | tag;
        prop_assert_eq!(
            decode_execution_word(raw, PointerWidth::Bits64),
            Err(WordError::ZeroOwnerSlot)
        );
    }
}
