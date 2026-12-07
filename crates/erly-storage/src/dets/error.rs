//! Error types for DETS parsing and traversal.

use thiserror::Error;

/// DETS parse / decode error.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum DetsError {
    /// Input is shorter than the v9 header (312 bytes including
    /// the reserved tail).
    #[error("input is too short for a v9 header ({len} bytes; need at least {needed})")]
    HeaderTruncated {
        /// Length of the supplied byte slice.
        len: usize,
        /// Minimum required length.
        needed: usize,
    },
    /// Input is too short to hold the 4-byte trailer after the header.
    #[error("input is too short for a v9 trailer ({len} bytes; need at least {needed})")]
    TrailerTruncated {
        /// Length of the supplied byte slice.
        len: usize,
        /// Minimum required length.
        needed: usize,
    },
    /// Magic cookie did not match the DETS magic value
    /// (`0x0abcdef`). Either the bytes are not a DETS file or the
    /// file is some other format.
    #[error("not a DETS file (cookie 0x{cookie:08x} != 0x0abcdef)")]
    NotADetsFile {
        /// The observed cookie value.
        cookie: u32,
    },
    /// File-format version was not 9.
    #[error("unsupported DETS version {version} (only version 9 is supported)")]
    BadVersion {
        /// The observed version field.
        version: u32,
    },
    /// Table-type word was not 1, 2, or 3.
    #[error("invalid DETS table-type code {code}")]
    InvalidTableType {
        /// The observed type code (a full 32-bit header word).
        code: u32,
    },
    /// Hash-method word was not 0 or 1.
    #[error("invalid DETS hash-method code {code}")]
    InvalidHashMethod {
        /// The observed hash-method code (a full 32-bit header word).
        code: u32,
    },
    /// The linear-hash header fields cannot describe a valid target slot.
    #[error("invalid DETS linear-hash state (m={m}, n={n}, next={next})")]
    InvalidHashState {
        /// Current base modulus.
        m: u32,
        /// Number of completed splits in the current round.
        n: u32,
        /// Number of allocated slots.
        next: u32,
    },
    /// `closed_properly` flag was neither 0 nor 1. OTP rejects this
    /// as a corrupt header rather than an unclosed file.
    #[error("invalid DETS closed_properly code {code} (must be 0 or 1)")]
    InvalidClosedFlag {
        /// The observed closed_properly value.
        code: u32,
    },
    /// `closed_properly` flag was zero. Strict [`parse`](crate::dets::parse)
    /// rejects with this error; [`parse_permissive`](crate::dets::parse_permissive)
    /// surfaces the file for inspection.
    #[error("DETS file was not closed properly (caller may retry with parse_permissive)")]
    NotClosed,
    /// Trailer self-consistency check failed: the 4-byte trailer
    /// at end-of-file did not match `eof - fl_base`.
    #[error("DETS trailer mismatch (trailer={trailer}, eof={eof}, fl_base={fl_base})")]
    TrailerMismatch {
        /// The observed trailer value.
        trailer: u32,
        /// The end-of-file offset.
        eof: u64,
        /// The recorded buddy-system base offset.
        fl_base: u32,
    },
    /// A pointer in the segment-array, segment table, slot, or
    /// collection header pointed outside the byte slice.
    #[error("DETS pointer 0x{offset:08x} exceeds input length {len}")]
    PointerOutOfRange {
        /// The pointer value.
        offset: u32,
        /// The input length.
        len: usize,
    },
    /// A slot has exactly one of its size and pointer words zero. OTP
    /// treats only `(0, 0)` as an empty slot; any other pair names a
    /// collection, so a half-empty slot is a damaged bucket and is not
    /// skipped.
    #[error("DETS slot at 0x{offset:08x} is half-empty (size {size}, pointer 0x{pointer:08x})")]
    SlotHalfEmpty {
        /// Size word of the slot.
        size: u32,
        /// Pointer word of the slot.
        pointer: u32,
        /// The slot's offset.
        offset: u32,
    },
    /// An object-collection's declared size exceeded its container.
    #[error("DETS collection size {declared} at 0x{offset:08x} exceeds container")]
    CollectionOverflow {
        /// The declared size from the collection header.
        declared: u32,
        /// The collection's offset.
        offset: u32,
    },
    /// A collection's status word is neither active nor free. Free
    /// collections are skipped by traversal; any other value means the slot
    /// does not point at a collection.
    #[error("DETS collection at 0x{offset:08x} has unrecognized status 0x{status:08x}")]
    CollectionStatus {
        /// The observed status word.
        status: u32,
        /// The collection's offset.
        offset: u32,
    },
    /// The slot's recorded collection size disagrees with the size word in
    /// the collection's own header.
    #[error(
        "DETS slot records collection size {slot_size} but the header at \
         0x{offset:08x} declares {declared}"
    )]
    CollectionSizeMismatch {
        /// Size recorded in the slot.
        slot_size: u32,
        /// Size declared by the collection header.
        declared: u32,
        /// The collection's offset.
        offset: u32,
    },
    /// An object's declared size (or a per-key group's declared
    /// size in bag / duplicate_bag) exceeded its collection.
    #[error("DETS object size {declared} at 0x{offset:08x} exceeds collection")]
    ObjectOverflow {
        /// The declared object size.
        declared: u32,
        /// The object's offset.
        offset: u32,
    },
    /// ETF decode of a stored object failed.
    #[error("ETF decode at 0x{offset:08x}: {source}")]
    Etf {
        /// The object's offset.
        offset: u32,
        /// The underlying ETF decode error.
        #[source]
        source: erly_etf::DecodeError,
    },
    /// A stored object was not a tuple. DETS object semantics
    /// require tuples; the key is a tuple element at `keypos`.
    #[error("DETS object at 0x{offset:08x} is not a tuple (got: {kind})")]
    ObjectNotTuple {
        /// The object's offset.
        offset: u32,
        /// Kind name of the offending term.
        kind: &'static str,
    },
    /// `keypos` was outside the tuple's arity.
    #[error("DETS keypos {keypos} out of range for arity {arity} at 0x{offset:08x}")]
    KeyposOutOfRange {
        /// The configured key position (1-indexed).
        keypos: u32,
        /// The actual tuple arity.
        arity: usize,
        /// The object's offset.
        offset: u32,
    },
    /// The v9(c) header MD5 digest did not match the recomputed value.
    /// v9(a) and v9(b) files (where the stored digest is all-zero) never
    /// trigger this error; [`DetsFile::verify_header_md5`](crate::dets::DetsFile::verify_header_md5)
    /// is a no-op for them.
    #[error("DETS header MD5 mismatch")]
    Md5Mismatch {
        /// The 16-byte digest as stored in the file header (offset 168).
        stored: [u8; 16],
        /// The 16-byte digest recomputed over the digested header span.
        computed: [u8; 16],
    },
    /// The ETF adapter violated the portable-hash source contract.
    ///
    /// Intrinsically nonportable term shapes use exact linear lookup instead;
    /// this variant is reserved for adapter invariants and future hash errors
    /// that would make a narrowed answer unsafe.
    #[error("portable hash failed: {source}")]
    PortableHash {
        /// The canonical portable-hash failure.
        #[source]
        source: erly_etf::portable_hash::HashError,
    },
}
