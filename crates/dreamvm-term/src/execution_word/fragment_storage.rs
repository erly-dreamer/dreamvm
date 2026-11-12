//! Private proof encoding for `fragment-word-v1` storage.
//!
//! Fragment words deliberately reuse selected `execution-word-v1` bit
//! patterns without becoming process execution values. Their reference tags
//! name only a segment and word offset in the same immutable backing. This
//! module proves the structural encoding and coordinate bounds; it does not
//! provide a builder, backing, directory, seal, projection, or owner lookup.

use core::mem::{align_of, size_of};
use core::num::NonZeroU32;

use super::{
    ATOM_INDEX_BITS, DecodedExecutionWord, EXTERNAL_OFFSET_SHIFT, ExecutionPrimaryTag,
    ExecutionWord, ExecutionWordError, ExecutionWordProof, HEADER_PAYLOAD_BITS, OWNER_SLOT_MASK,
    OWNER_SLOT_SHIFT, ObjectHeader, ObjectKind, ObjectStorageControl, ObjectStorageWord,
    SPECIAL_NON_VALUE, TAG_BITS, TAG_MASK, decode_heap_control,
};

/// Largest one-based segment identity carried by a Fragment-local reference.
pub const MAX_FRAGMENT_SEGMENT_ID: u32 = OWNER_SLOT_MASK as u32;
/// Largest zero-based word offset carried by a Fragment-local reference.
pub const MAX_FRAGMENT_WORD_OFFSET: u64 = (1_u64 << (64 - EXTERNAL_OFFSET_SHIFT)) - 1;
/// Largest word count in one Fragment segment.
///
/// Unlike [`MAX_FRAGMENT_WORD_OFFSET`], this is an extent and therefore
/// includes the exclusive end after the final representable offset.
pub const MAX_FRAGMENT_SEGMENT_WORDS: u64 = MAX_FRAGMENT_WORD_OFFSET + 1;

const _: () = {
    assert!(MAX_FRAGMENT_SEGMENT_ID == super::MAX_EXECUTION_EXTERNAL_OWNER_SLOT);
    assert!(MAX_FRAGMENT_WORD_OFFSET == super::MAX_EXECUTION_EXTERNAL_OFFSET_WORDS);
    assert!(MAX_FRAGMENT_SEGMENT_WORDS == 1_u64 << 33);
    assert!(HEADER_PAYLOAD_BITS == 50);
    assert!(ATOM_INDEX_BITS == 24);
};

/// Checked Fragment and immutable-storage coordinate failure.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StorageCoordinateError {
    /// Segment zero is not a valid local identity.
    ZeroSegmentId,
    /// A segment identity exceeded its 28-bit field.
    SegmentIdOutOfRange(u64),
    /// A word offset exceeded its 33-bit field.
    WordOffsetOutOfRange(u64),
    /// A word count exceeded one complete 64 GiB segment.
    WordCountOutOfRange(u64),
    /// Adding a checked offset and count overflowed.
    WordRangeOverflow {
        /// First word in the requested range.
        first_word: u64,
        /// Number of words in the requested range.
        word_count: u64,
    },
    /// A checked range exceeded its segment's published word count.
    WordRangeOutsideSegment {
        /// First word in the requested range.
        first_word: u64,
        /// Number of words in the requested range.
        word_count: u64,
        /// Complete published size of the segment.
        segment_words: u64,
    },
}

/// One-based local segment identity in a Fragment or immutable owner.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(transparent)]
pub struct SegmentId(NonZeroU32);

impl SegmentId {
    /// Construct one checked 28-bit, one-based segment identity.
    ///
    /// # Errors
    ///
    /// Rejects zero and values above [`MAX_FRAGMENT_SEGMENT_ID`].
    pub const fn new(value: u32) -> Result<Self, StorageCoordinateError> {
        if value == 0 {
            return Err(StorageCoordinateError::ZeroSegmentId);
        }
        if value > MAX_FRAGMENT_SEGMENT_ID {
            return Err(StorageCoordinateError::SegmentIdOutOfRange(value as u64));
        }
        match NonZeroU32::new(value) {
            Some(value) => Ok(Self(value)),
            None => Err(StorageCoordinateError::ZeroSegmentId),
        }
    }

    /// Return the one-based segment identity.
    #[must_use]
    pub const fn get(self) -> u32 {
        self.0.get()
    }
}

/// Zero-based word offset within one Fragment or immutable segment.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(transparent)]
pub struct WordOffset(u64);

impl WordOffset {
    /// Construct one checked 33-bit word offset.
    ///
    /// # Errors
    ///
    /// Rejects values above [`MAX_FRAGMENT_WORD_OFFSET`].
    pub const fn new(value: u64) -> Result<Self, StorageCoordinateError> {
        if value > MAX_FRAGMENT_WORD_OFFSET {
            return Err(StorageCoordinateError::WordOffsetOutOfRange(value));
        }
        Ok(Self(value))
    }

    /// Return the zero-based word offset.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }

    /// Validate a range against one exact segment extent.
    ///
    /// Empty ranges are valid when their first word is at or before the
    /// segment's exclusive end. A full segment is represented by offset zero,
    /// count `2^33`, and segment extent `2^33`.
    ///
    /// # Errors
    ///
    /// Rejects checked-add overflow or an exclusive end beyond
    /// `segment_words`.
    pub fn checked_end(
        self,
        len: WordCount,
        segment_words: WordCount,
    ) -> Result<u64, StorageCoordinateError> {
        let end = self
            .0
            .checked_add(len.0)
            .ok_or(StorageCoordinateError::WordRangeOverflow {
                first_word: self.0,
                word_count: len.0,
            })?;
        if end > segment_words.0 {
            return Err(StorageCoordinateError::WordRangeOutsideSegment {
                first_word: self.0,
                word_count: len.0,
                segment_words: segment_words.0,
            });
        }
        Ok(end)
    }
}

/// Word extent within one Fragment or immutable segment.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(transparent)]
pub struct WordCount(u64);

impl WordCount {
    /// Construct one checked segment or range word count.
    ///
    /// Zero represents an empty range. `2^33` represents one complete 64 GiB
    /// segment from offset zero.
    ///
    /// # Errors
    ///
    /// Rejects values above [`MAX_FRAGMENT_SEGMENT_WORDS`].
    pub const fn new(value: u64) -> Result<Self, StorageCoordinateError> {
        if value > MAX_FRAGMENT_SEGMENT_WORDS {
            return Err(StorageCoordinateError::WordCountOutOfRange(value));
        }
        Ok(Self(value))
    }

    /// Return the word count.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// Shape of one Fragment-local reference.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FragmentReferenceKind {
    /// Headered object in the named segment.
    Boxed,
    /// Headerless two-word cons cell in the named segment.
    Cons,
}

impl FragmentReferenceKind {
    const fn tag(self) -> ExecutionPrimaryTag {
        match self {
            Self::Boxed => ExecutionPrimaryTag::ExternalBoxed,
            Self::Cons => ExecutionPrimaryTag::ExternalCons,
        }
    }
}

/// Structurally decoded Fragment-local reference.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FragmentReference {
    kind: FragmentReferenceKind,
    segment: SegmentId,
    word_offset: WordOffset,
}

impl FragmentReference {
    /// Referenced object shape.
    #[must_use]
    pub const fn kind(self) -> FragmentReferenceKind {
        self.kind
    }

    /// One-based segment identity in the same Fragment backing.
    #[must_use]
    pub const fn segment(self) -> SegmentId {
        self.segment
    }

    /// Zero-based word offset in the named segment.
    #[must_use]
    pub const fn word_offset(self) -> WordOffset {
        self.word_offset
    }
}

/// Structurally decoded `fragment-word-v1` value or object header.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodedFragmentStorageWord {
    /// Signed i60 immediate.
    Small(i64),
    /// Canonical atom registry index.
    Atom(u32),
    /// Empty list.
    Nil,
    /// Canonical zero-word tuple.
    EmptyTuple,
    /// Reference to an object in the same Fragment backing.
    Local(FragmentReference),
    /// Canonical `object-header-v1` header.
    Header(ObjectHeader),
}

/// Structural `fragment-word-v1` encoding or state failure.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FragmentStorageWordError {
    /// A local segment or word coordinate was invalid.
    Coordinate(StorageCoordinateError),
    /// A shared immediate or object-header bit pattern was malformed.
    Word(ExecutionWordError),
    /// A process-direct class appeared in Fragment storage.
    DirectReferenceForbidden(FragmentReferenceKind),
    /// The interpreter-private non-value appeared in Fragment storage.
    InternalNonValueForbidden,
    /// Collector-private forwarding state appeared in Fragment storage.
    ForwardingForbidden,
    /// Unpublished allocator storage appeared in Fragment storage.
    UninitializedForbidden,
    /// Allocator-owned free storage appeared in Fragment storage.
    FreeForbidden,
}

impl From<StorageCoordinateError> for FragmentStorageWordError {
    fn from(error: StorageCoordinateError) -> Self {
        Self::Coordinate(error)
    }
}

impl From<ExecutionWordError> for FragmentStorageWordError {
    fn from(error: ExecutionWordError) -> Self {
        Self::Word(error)
    }
}

/// Exact private 64-bit inert Fragment storage word.
///
/// This type is distinct from [`ExecutionWord`]. Compatible immediate,
/// local-reference, and header bits do not grant conversion between the two
/// storage domains. A decoded local reference carries no backing, directory,
/// seal, object-start, shape, projection, or lifetime authority.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(transparent)]
pub struct FragmentStorageWord {
    raw: u64,
}

const _: () = {
    assert!(size_of::<FragmentStorageWord>() == 8);
    assert!(align_of::<FragmentStorageWord>() == 8);
};

impl FragmentStorageWord {
    const fn from_bits(raw: u64) -> Self {
        Self { raw }
    }

    fn small(value: i64) -> Result<Self, FragmentStorageWordError> {
        Ok(Self::from_bits(ExecutionWord::small(value)?.raw()))
    }

    fn atom(index: u32) -> Result<Self, FragmentStorageWordError> {
        Ok(Self::from_bits(ExecutionWord::atom(index)?.raw()))
    }

    const fn nil() -> Self {
        Self::from_bits(ExecutionWord::nil().raw())
    }

    pub(super) const fn empty_tuple() -> Self {
        Self::from_bits(ExecutionWord::empty_tuple().raw())
    }

    const fn local(
        kind: FragmentReferenceKind,
        segment: SegmentId,
        word_offset: WordOffset,
    ) -> Self {
        Self::from_bits(
            (word_offset.get() << EXTERNAL_OFFSET_SHIFT)
                | ((segment.get() as u64) << OWNER_SLOT_SHIFT)
                | kind.tag().bits(),
        )
    }

    fn header(kind: ObjectKind, payload_words: u64) -> Result<Self, FragmentStorageWordError> {
        Ok(Self::from_bits(
            ObjectStorageWord::header(kind, payload_words)?.raw(),
        ))
    }

    /// Encode one source RegionSet immediate for the private detach path.
    pub(super) fn from_region_set_immediate(
        word: ExecutionWord,
    ) -> Result<Self, FragmentStorageWordError> {
        match word.decode()? {
            DecodedExecutionWord::Small(value) => Self::small(value),
            DecodedExecutionWord::Atom(index) => Self::atom(index),
            DecodedExecutionWord::EmptyTuple => Ok(Self::empty_tuple()),
            DecodedExecutionWord::Nil => Ok(Self::nil()),
            DecodedExecutionWord::LocalPid { .. } => Err(
                FragmentStorageWordError::DirectReferenceForbidden(FragmentReferenceKind::Boxed),
            ),
            DecodedExecutionWord::NonValue => {
                Err(FragmentStorageWordError::InternalNonValueForbidden)
            }
            DecodedExecutionWord::Direct(reference) => Err(
                FragmentStorageWordError::DirectReferenceForbidden(match reference.kind() {
                    super::DirectKind::Boxed => FragmentReferenceKind::Boxed,
                    super::DirectKind::Cons => FragmentReferenceKind::Cons,
                }),
            ),
            DecodedExecutionWord::External(reference) => Err(
                FragmentStorageWordError::DirectReferenceForbidden(match reference.kind() {
                    super::ExternalKind::Boxed => FragmentReferenceKind::Boxed,
                    super::ExternalKind::Cons => FragmentReferenceKind::Cons,
                }),
            ),
        }
    }

    /// Encode one exact source RegionSet edge for the private detach path.
    pub(super) const fn from_region_set_local(
        kind: FragmentReferenceKind,
        segment: SegmentId,
        word_offset: WordOffset,
    ) -> Self {
        Self::local(kind, segment, word_offset)
    }

    /// Encode one source RegionSet header for the private detach path.
    pub(super) fn from_region_set_header(
        kind: ObjectKind,
        payload_words: u64,
    ) -> Result<Self, FragmentStorageWordError> {
        Self::header(kind, payload_words)
    }

    /// Encode one scanner-owned scalar for the private RegionSet detach path.
    pub(super) const fn from_region_set_scalar(raw: u64) -> Self {
        Self::scalar_payload(raw)
    }

    /// Retain one scanner-owned scalar payload word.
    ///
    /// The enclosing object's exact immutable scanner, not the low tag bits,
    /// assigns meaning to this word. This constructor remains private to the
    /// Fragment implementation so a term-bearing field cannot acquire scalar
    /// payload authority accidentally.
    pub(super) const fn scalar_payload(raw: u64) -> Self {
        Self::from_bits(raw)
    }

    fn decode_raw(raw: u64) -> Result<DecodedFragmentStorageWord, FragmentStorageWordError> {
        match raw & TAG_MASK {
            tag if tag == ExecutionPrimaryTag::DirectBoxed.bits() => Err(
                FragmentStorageWordError::DirectReferenceForbidden(FragmentReferenceKind::Boxed),
            ),
            tag if tag == ExecutionPrimaryTag::DirectCons.bits() => Err(
                FragmentStorageWordError::DirectReferenceForbidden(FragmentReferenceKind::Cons),
            ),
            tag if tag == ExecutionPrimaryTag::Small.bits() => {
                Ok(DecodedFragmentStorageWord::Small((raw as i64) >> TAG_BITS))
            }
            tag if tag == ExecutionPrimaryTag::Atom.bits() => {
                match ExecutionWord::decode_raw(raw)? {
                    DecodedExecutionWord::Atom(index) => {
                        Ok(DecodedFragmentStorageWord::Atom(index))
                    }
                    _ => unreachable!("the atom tag has one decoded execution shape"),
                }
            }
            tag if tag == ExecutionPrimaryTag::ExternalBoxed.bits()
                || tag == ExecutionPrimaryTag::ExternalCons.bits() =>
            {
                let segment = SegmentId::new(((raw >> OWNER_SLOT_SHIFT) & OWNER_SLOT_MASK) as u32)?;
                let word_offset = WordOffset::new(raw >> EXTERNAL_OFFSET_SHIFT)?;
                let kind = if tag == ExecutionPrimaryTag::ExternalBoxed.bits() {
                    FragmentReferenceKind::Boxed
                } else {
                    FragmentReferenceKind::Cons
                };
                Ok(DecodedFragmentStorageWord::Local(FragmentReference {
                    kind,
                    segment,
                    word_offset,
                }))
            }
            tag if tag == ExecutionPrimaryTag::Special.bits() => {
                if raw == Self::nil().raw() {
                    Ok(DecodedFragmentStorageWord::Nil)
                } else if raw == Self::empty_tuple().raw() {
                    Ok(DecodedFragmentStorageWord::EmptyTuple)
                } else if raw >> TAG_BITS == SPECIAL_NON_VALUE {
                    Err(FragmentStorageWordError::InternalNonValueForbidden)
                } else {
                    Err(ExecutionWordError::UnknownSpecial(raw >> TAG_BITS).into())
                }
            }
            tag if tag == ExecutionPrimaryTag::HeapControl.bits() => {
                match decode_heap_control(raw)? {
                    ObjectStorageControl::Header(header) => {
                        Ok(DecodedFragmentStorageWord::Header(header))
                    }
                    ObjectStorageControl::Forwarding { .. } => {
                        Err(FragmentStorageWordError::ForwardingForbidden)
                    }
                    ObjectStorageControl::Uninitialized => {
                        Err(FragmentStorageWordError::UninitializedForbidden)
                    }
                    ObjectStorageControl::Free => Err(FragmentStorageWordError::FreeForbidden),
                }
            }
            _ => unreachable!("the three-bit primary table is exhaustive"),
        }
    }

    pub(super) const fn raw(self) -> u64 {
        self.raw
    }

    /// Read one word only after an exact object scanner classified its field
    /// as scalar payload rather than term-bearing storage.
    pub(super) const fn scalar_payload_bits(self) -> u64 {
        self.raw
    }

    pub(super) fn decode(self) -> Result<DecodedFragmentStorageWord, FragmentStorageWordError> {
        Self::decode_raw(self.raw)
    }

    #[cfg(test)]
    pub(super) const fn from_test_bits(raw: u64) -> Self {
        Self::from_bits(raw)
    }
}

impl ExecutionWordProof {
    /// Mint a proof-only Fragment i60 immediate.
    ///
    /// # Errors
    ///
    /// Rejects a value that requires a bignum object.
    pub fn fragment_small(
        &self,
        value: i64,
    ) -> Result<FragmentStorageWord, FragmentStorageWordError> {
        FragmentStorageWord::small(value)
    }

    /// Mint a proof-only Fragment atom immediate.
    ///
    /// # Errors
    ///
    /// Rejects an index above the canonical 24-bit ceiling.
    pub fn fragment_atom(
        &self,
        index: u32,
    ) -> Result<FragmentStorageWord, FragmentStorageWordError> {
        FragmentStorageWord::atom(index)
    }

    /// Mint the proof-only zero-word Fragment empty tuple encoding.
    #[must_use]
    pub const fn fragment_empty_tuple(&self) -> FragmentStorageWord {
        FragmentStorageWord::empty_tuple()
    }

    /// Mint the proof-only Fragment nil encoding.
    #[must_use]
    pub const fn fragment_nil(&self) -> FragmentStorageWord {
        FragmentStorageWord::nil()
    }

    /// Mint one proof-only Fragment-local reference.
    #[must_use]
    pub const fn fragment_local(
        &self,
        kind: FragmentReferenceKind,
        segment: SegmentId,
        word_offset: WordOffset,
    ) -> FragmentStorageWord {
        FragmentStorageWord::local(kind, segment, word_offset)
    }

    /// Mint one proof-only canonical Fragment object header.
    ///
    /// # Errors
    ///
    /// Rejects a payload above the canonical 50-bit header field.
    pub fn fragment_header(
        &self,
        kind: ObjectKind,
        payload_words: u64,
    ) -> Result<FragmentStorageWord, FragmentStorageWordError> {
        FragmentStorageWord::header(kind, payload_words)
    }

    /// Classify arbitrary Fragment storage bits without owner authority.
    ///
    /// # Errors
    ///
    /// Rejects malformed bits and every process-direct, interpreter-private,
    /// collector-private, allocator-private, or reserved state.
    pub fn classify_fragment_raw(
        &self,
        raw: u64,
    ) -> Result<DecodedFragmentStorageWord, FragmentStorageWordError> {
        FragmentStorageWord::decode_raw(raw)
    }

    /// Classify an already validated proof-only Fragment storage word.
    ///
    /// # Errors
    ///
    /// Rejects any state that cannot appear in sealed Fragment storage.
    pub fn classify_fragment(
        &self,
        word: FragmentStorageWord,
    ) -> Result<DecodedFragmentStorageWord, FragmentStorageWordError> {
        word.decode()
    }

    /// Read proof-only Fragment storage bits.
    #[must_use]
    pub const fn fragment_bits(&self, word: FragmentStorageWord) -> u64 {
        word.raw()
    }
}

#[cfg(test)]
mod tests {
    use super::super::{MAX_ATOM_INDEX, SMALL_MAX, SMALL_MIN};
    use super::*;

    use proptest::prelude::*;

    #[test]
    fn fragment_words_are_distinct_inert_bits() {
        fn assert_inert_word<T: Copy + Send + Sync>() {}

        assert_inert_word::<FragmentStorageWord>();
        assert_eq!(size_of::<FragmentStorageWord>(), 8);
        assert_eq!(align_of::<FragmentStorageWord>(), 8);
        assert!(!core::mem::needs_drop::<FragmentStorageWord>());
    }

    #[test]
    fn storage_coordinate_boundaries_are_exact() {
        assert_eq!(
            SegmentId::new(0),
            Err(StorageCoordinateError::ZeroSegmentId)
        );
        assert_eq!(SegmentId::new(1).unwrap().get(), 1);
        assert_eq!(
            SegmentId::new(MAX_FRAGMENT_SEGMENT_ID).unwrap().get(),
            MAX_FRAGMENT_SEGMENT_ID
        );
        assert_eq!(
            SegmentId::new(MAX_FRAGMENT_SEGMENT_ID + 1),
            Err(StorageCoordinateError::SegmentIdOutOfRange(
                u64::from(MAX_FRAGMENT_SEGMENT_ID) + 1
            ))
        );

        assert_eq!(WordOffset::new(0).unwrap().get(), 0);
        assert_eq!(
            WordOffset::new(MAX_FRAGMENT_WORD_OFFSET).unwrap().get(),
            MAX_FRAGMENT_WORD_OFFSET
        );
        assert_eq!(
            WordOffset::new(MAX_FRAGMENT_WORD_OFFSET + 1),
            Err(StorageCoordinateError::WordOffsetOutOfRange(
                MAX_FRAGMENT_WORD_OFFSET + 1
            ))
        );

        assert_eq!(WordCount::new(0).unwrap().get(), 0);
        assert_eq!(
            WordCount::new(MAX_FRAGMENT_SEGMENT_WORDS).unwrap().get(),
            MAX_FRAGMENT_SEGMENT_WORDS
        );
        assert_eq!(
            WordCount::new(MAX_FRAGMENT_SEGMENT_WORDS + 1),
            Err(StorageCoordinateError::WordCountOutOfRange(
                MAX_FRAGMENT_SEGMENT_WORDS + 1
            ))
        );
    }

    #[test]
    fn storage_range_law_accepts_empty_and_full_segments() {
        let empty = WordCount::new(0).unwrap();
        let one = WordCount::new(1).unwrap();
        let full = WordCount::new(MAX_FRAGMENT_SEGMENT_WORDS).unwrap();
        let zero = WordOffset::new(0).unwrap();
        let last = WordOffset::new(MAX_FRAGMENT_WORD_OFFSET).unwrap();

        assert_eq!(zero.checked_end(empty, empty), Ok(0));
        assert_eq!(zero.checked_end(full, full), Ok(MAX_FRAGMENT_SEGMENT_WORDS));
        assert_eq!(last.checked_end(one, full), Ok(MAX_FRAGMENT_SEGMENT_WORDS));
        assert_eq!(last.checked_end(empty, full), Ok(MAX_FRAGMENT_WORD_OFFSET));
        assert_eq!(
            last.checked_end(WordCount::new(2).unwrap(), full),
            Err(StorageCoordinateError::WordRangeOutsideSegment {
                first_word: MAX_FRAGMENT_WORD_OFFSET,
                word_count: 2,
                segment_words: MAX_FRAGMENT_SEGMENT_WORDS,
            })
        );

        let impossible_first = WordOffset(u64::MAX);
        assert_eq!(
            impossible_first.checked_end(one, full),
            Err(StorageCoordinateError::WordRangeOverflow {
                first_word: u64::MAX,
                word_count: 1,
            })
        );
    }

    #[test]
    fn portable_immediates_reuse_execution_word_bits() {
        for value in [SMALL_MIN, -1, 0, 1, SMALL_MAX] {
            assert_eq!(
                FragmentStorageWord::small(value).unwrap().raw(),
                ExecutionWord::small(value).unwrap().raw()
            );
        }
        assert_eq!(FragmentStorageWord::nil().raw(), ExecutionWord::nil().raw());

        let index = 17;
        assert_eq!(
            FragmentStorageWord::atom(index).unwrap().raw(),
            ExecutionWord::atom(index).unwrap().raw()
        );
    }

    #[test]
    fn fragment_local_reference_boundaries_round_trip() {
        let segment = SegmentId::new(MAX_FRAGMENT_SEGMENT_ID).unwrap();
        let word_offset = WordOffset::new(MAX_FRAGMENT_WORD_OFFSET).unwrap();

        for kind in [FragmentReferenceKind::Boxed, FragmentReferenceKind::Cons] {
            let word = FragmentStorageWord::local(kind, segment, word_offset);
            assert_eq!(
                word.decode(),
                Ok(DecodedFragmentStorageWord::Local(FragmentReference {
                    kind,
                    segment,
                    word_offset,
                }))
            );
        }

        for tag in [
            ExecutionPrimaryTag::ExternalBoxed,
            ExecutionPrimaryTag::ExternalCons,
        ] {
            assert_eq!(
                FragmentStorageWord::decode_raw(tag.bits()),
                Err(FragmentStorageWordError::Coordinate(
                    StorageCoordinateError::ZeroSegmentId
                ))
            );
        }
    }

    #[test]
    fn process_and_mutable_heap_states_are_always_forbidden() {
        assert_eq!(
            FragmentStorageWord::decode_raw(ExecutionPrimaryTag::DirectBoxed.bits()),
            Err(FragmentStorageWordError::DirectReferenceForbidden(
                FragmentReferenceKind::Boxed
            ))
        );
        assert_eq!(
            FragmentStorageWord::decode_raw(ExecutionPrimaryTag::DirectCons.bits()),
            Err(FragmentStorageWordError::DirectReferenceForbidden(
                FragmentReferenceKind::Cons
            ))
        );
        assert_eq!(
            FragmentStorageWord::decode_raw(ExecutionWord::non_value().raw()),
            Err(FragmentStorageWordError::InternalNonValueForbidden)
        );
        assert_eq!(
            FragmentStorageWord::decode_raw(ObjectStorageWord::forwarding(0).unwrap().raw()),
            Err(FragmentStorageWordError::ForwardingForbidden)
        );
        assert_eq!(
            FragmentStorageWord::decode_raw(ObjectStorageWord::uninitialized().raw()),
            Err(FragmentStorageWordError::UninitializedForbidden)
        );
        assert_eq!(
            FragmentStorageWord::decode_raw(ObjectStorageWord::free().raw()),
            Err(FragmentStorageWordError::FreeForbidden)
        );
    }

    #[test]
    fn malformed_fragment_states_retain_exact_structural_errors() {
        let bad_atom =
            ((u64::from(MAX_ATOM_INDEX) + 1) << TAG_BITS) | ExecutionPrimaryTag::Atom.bits();
        assert_eq!(
            FragmentStorageWord::decode_raw(bad_atom),
            Err(FragmentStorageWordError::Word(
                ExecutionWordError::AtomIndexOutOfRange(u64::from(MAX_ATOM_INDEX) + 1)
            ))
        );
        assert_eq!(
            FragmentStorageWord::decode_raw((6 << TAG_BITS) | ExecutionPrimaryTag::Special.bits()),
            Err(FragmentStorageWordError::Word(
                ExecutionWordError::UnknownSpecial(6)
            ))
        );

        let dirty_free = ObjectStorageWord::from_raw(
            (1_u64 << super::super::FORWARD_PAYLOAD_SHIFT)
                | (super::super::CONTROL_FREE << super::super::CONTROL_CLASS_SHIFT)
                | ExecutionPrimaryTag::HeapControl.bits(),
        );
        assert_eq!(
            FragmentStorageWord::decode_raw(dirty_free.raw()),
            Err(FragmentStorageWordError::Word(
                ExecutionWordError::ReservedControlPayload {
                    class: super::super::CONTROL_FREE,
                    payload: 1,
                }
            ))
        );

        let reserved = ObjectStorageWord::from_raw(
            (4_u64 << super::super::CONTROL_CLASS_SHIFT) | ExecutionPrimaryTag::HeapControl.bits(),
        );
        assert_eq!(
            FragmentStorageWord::decode_raw(reserved.raw()),
            Err(FragmentStorageWordError::Word(
                ExecutionWordError::UnknownControlClass(4)
            ))
        );

        let unknown_header = ObjectStorageWord::from_raw(
            (0x10_u64 << super::super::HEADER_KIND_SHIFT) | ExecutionPrimaryTag::HeapControl.bits(),
        );
        assert_eq!(
            FragmentStorageWord::decode_raw(unknown_header.raw()),
            Err(FragmentStorageWordError::Word(
                ExecutionWordError::UnknownObjectKind(0x10)
            ))
        );

        let oversized_forward = ObjectStorageWord::from_raw(
            ((super::super::MAX_FORWARD_OFFSET_WORDS + 1) << super::super::FORWARD_PAYLOAD_SHIFT)
                | (super::super::CONTROL_FORWARD << super::super::CONTROL_CLASS_SHIFT)
                | ExecutionPrimaryTag::HeapControl.bits(),
        );
        assert_eq!(
            FragmentStorageWord::decode_raw(oversized_forward.raw()),
            Err(FragmentStorageWordError::Word(
                ExecutionWordError::ForwardOffsetOutOfRange(
                    super::super::MAX_FORWARD_OFFSET_WORDS + 1
                )
            ))
        );
    }

    #[test]
    fn canonical_object_headers_are_fragment_storage() {
        for kind in ObjectKind::ALL {
            let word = FragmentStorageWord::header(kind, 0).unwrap();
            assert_eq!(
                word.decode(),
                Ok(DecodedFragmentStorageWord::Header(ObjectHeader {
                    kind,
                    payload_words: 0,
                }))
            );
        }
    }

    proptest! {
        #[test]
        fn arbitrary_u64_fragment_classification_is_total(raw in any::<u64>()) {
            if let Ok(decoded) = FragmentStorageWord::decode_raw(raw) {
                prop_assert!(matches!(
                    decoded,
                    DecodedFragmentStorageWord::Small(_)
                        | DecodedFragmentStorageWord::Atom(_)
                        | DecodedFragmentStorageWord::EmptyTuple
                        | DecodedFragmentStorageWord::Nil
                        | DecodedFragmentStorageWord::Local(_)
                        | DecodedFragmentStorageWord::Header(_)
                ));
            }
        }

        #[test]
        fn every_fragment_i60_round_trips(value in SMALL_MIN..=SMALL_MAX) {
            prop_assert_eq!(
                FragmentStorageWord::small(value).unwrap().decode().unwrap(),
                DecodedFragmentStorageWord::Small(value)
            );
        }

        #[test]
        fn every_fragment_atom_round_trips(index in 0_u32..=MAX_ATOM_INDEX) {
            prop_assert_eq!(
                FragmentStorageWord::atom(index).unwrap().decode().unwrap(),
                DecodedFragmentStorageWord::Atom(index)
            );
        }

        #[test]
        fn every_fragment_local_reference_round_trips(
            segment in 1_u32..=MAX_FRAGMENT_SEGMENT_ID,
            word_offset in 0_u64..=MAX_FRAGMENT_WORD_OFFSET,
            cons in any::<bool>(),
        ) {
            let segment = SegmentId::new(segment).unwrap();
            let word_offset = WordOffset::new(word_offset).unwrap();
            let kind = if cons {
                FragmentReferenceKind::Cons
            } else {
                FragmentReferenceKind::Boxed
            };
            prop_assert_eq!(
                FragmentStorageWord::local(kind, segment, word_offset).decode().unwrap(),
                DecodedFragmentStorageWord::Local(FragmentReference {
                    kind,
                    segment,
                    word_offset,
                })
            );
        }

        #[test]
        fn every_checked_fragment_range_obeys_the_frozen_bound(
            first in 0_u64..=MAX_FRAGMENT_WORD_OFFSET,
            len in 0_u64..=MAX_FRAGMENT_SEGMENT_WORDS,
            segment_words in 0_u64..=MAX_FRAGMENT_SEGMENT_WORDS,
        ) {
            let first = WordOffset::new(first).unwrap();
            let len = WordCount::new(len).unwrap();
            let segment_words = WordCount::new(segment_words).unwrap();
            let end = first.get() + len.get();

            match first.checked_end(len, segment_words) {
                Ok(actual) => {
                    prop_assert_eq!(actual, end);
                    prop_assert!(end <= segment_words.get());
                }
                Err(StorageCoordinateError::WordRangeOutsideSegment {
                    first_word,
                    word_count,
                    segment_words: actual_segment_words,
                }) => {
                    prop_assert_eq!(first_word, first.get());
                    prop_assert_eq!(word_count, len.get());
                    prop_assert_eq!(actual_segment_words, segment_words.get());
                    prop_assert!(end > segment_words.get());
                }
                Err(error) => prop_assert!(false, "unexpected checked-range error: {error:?}"),
            }
        }

        #[test]
        fn every_fragment_object_header_round_trips(
            kind_index in 0_usize..ObjectKind::ALL.len(),
            payload_words in 0_u64..=super::super::MAX_OBJECT_HEADER_PAYLOAD_WORDS,
        ) {
            let kind = ObjectKind::ALL[kind_index];
            prop_assert_eq!(
                FragmentStorageWord::header(kind, payload_words).unwrap().decode().unwrap(),
                DecodedFragmentStorageWord::Header(ObjectHeader {
                    kind,
                    payload_words,
                })
            );
        }
    }
}
